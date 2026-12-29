use crate::crc32;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// Hard ceiling on a single WAL frame payload (16 MB) to prevent bogus length OOM attacks.
pub const MAX_WAL_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling on a single WAL file read during crash recovery (64 MB).
pub const MAX_WAL_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditOp {
    Insert { byte_idx: usize, text: String },
    Delete { byte_idx: usize, len: usize },
}

pub struct WalJournal {
    path: PathBuf,
    writer: BufWriter<File>,
    scratch: Vec<u8>,
    written_bytes: u64,
}

fn ensure_wal_not_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "WAL path must be a regular non-symlink file",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn encoded_frame_len(op: &EditOp) -> Option<usize> {
    let payload_len = match op {
        EditOp::Insert { text, .. } => 13usize.checked_add(text.len())?,
        EditOp::Delete { .. } => 17usize,
    };
    if payload_len > MAX_WAL_FRAME_BYTES {
        return None;
    }
    payload_len.checked_add(8)
}

fn read_u32_le(slice: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = slice.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(slice: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = slice.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

impl WalJournal {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        ensure_wal_not_symlink(&path)?;
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WAL path is not a regular file",
            ));
        }
        Ok(Self {
            path,
            writer: BufWriter::new(file),
            scratch: Vec::with_capacity(64),
            written_bytes: meta.len(),
        })
    }

    pub fn can_append(&self, extra_frame_bytes: usize) -> bool {
        self.written_bytes
            .checked_add(extra_frame_bytes as u64)
            .is_some_and(|total| total <= MAX_WAL_FILE_BYTES)
    }

    pub fn append(&mut self, op: &EditOp) -> io::Result<()> {
        self.scratch.clear();
        // Reserve 4 bytes for the payload length prefix.
        self.scratch.extend_from_slice(&[0u8; 4]);
        match op {
            EditOp::Insert { byte_idx, text } => {
                if text.len() > MAX_WAL_FRAME_BYTES.saturating_sub(13) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "WAL insert payload exceeds maximum frame size",
                    ));
                }
                let text_len = u32::try_from(text.len()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "WAL insert length overflow")
                })?;
                self.scratch.push(1);
                self.scratch
                    .extend_from_slice(&(*byte_idx as u64).to_le_bytes());
                self.scratch.extend_from_slice(&text_len.to_le_bytes());
                self.scratch.extend_from_slice(text.as_bytes());
            }
            EditOp::Delete { byte_idx, len } => {
                self.scratch.push(2);
                self.scratch
                    .extend_from_slice(&(*byte_idx as u64).to_le_bytes());
                self.scratch.extend_from_slice(&(*len as u64).to_le_bytes());
            }
        }
        let payload_len = u32::try_from(self.scratch.len().saturating_sub(4)).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "WAL frame length overflow")
        })?;
        self.scratch[..4].copy_from_slice(&payload_len.to_le_bytes());
        let crc = crc32::checksum(&self.scratch[4..]);
        self.scratch.extend_from_slice(&crc.to_le_bytes());
        if !self.can_append(self.scratch.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WAL journal reached maximum size limit; save the file to reset it",
            ));
        }
        self.writer.write_all(&self.scratch)?;
        self.writer.flush()?;
        self.written_bytes = self.written_bytes.saturating_add(self.scratch.len() as u64);
        Ok(())
    }

    pub fn replay(path: impl AsRef<Path>) -> io::Result<Vec<EditOp>> {
        let path = path.as_ref();
        ensure_wal_not_symlink(path)?;
        let file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MAX_WAL_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WAL file exceeds maximum recovery size or is not a regular file",
            ));
        }

        let mut raw = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
        file.take(MAX_WAL_FILE_BYTES + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > MAX_WAL_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WAL file grew beyond maximum recovery size during replay",
            ));
        }

        let mut ops = Vec::new();
        let mut pos = 0usize;
        while pos.saturating_add(8) <= raw.len() {
            let Some(len_u32) = read_u32_le(&raw, pos) else {
                break;
            };
            let len = len_u32 as usize;
            if len == 0 || len > MAX_WAL_FRAME_BYTES {
                break; // bogus or oversized frame length: stop cleanly
            }
            let Some(payload_start) = pos.checked_add(4) else {
                break;
            };
            let Some(payload_end) = payload_start.checked_add(len) else {
                break;
            };
            let Some(frame_end) = payload_end.checked_add(4) else {
                break;
            };
            if frame_end > raw.len() {
                break; // truncated frame at crash boundary: discard safely
            }
            let payload = &raw[payload_start..payload_end];
            let Some(expected_crc) = read_u32_le(&raw, payload_end) else {
                break;
            };
            pos = frame_end;

            if crc32::checksum(payload) != expected_crc {
                break;
            }
            match payload[0] {
                1 if payload.len() >= 13 => {
                    let (Some(byte_idx_u64), Some(text_len_u32)) =
                        (read_u64_le(payload, 1), read_u32_le(payload, 9))
                    else {
                        break;
                    };
                    let Ok(byte_idx) = usize::try_from(byte_idx_u64) else {
                        break;
                    };
                    let text_len = text_len_u32 as usize;
                    if 13usize.checked_add(text_len) != Some(payload.len()) {
                        break;
                    }
                    // Invalid UTF-8 indicates corruption: stop replaying to avoid shifted offsets.
                    let Ok(s) = std::str::from_utf8(&payload[13..]) else {
                        break;
                    };
                    ops.push(EditOp::Insert {
                        byte_idx,
                        text: s.to_owned(),
                    });
                }
                2 if payload.len() == 17 => {
                    let (Some(byte_idx_u64), Some(del_len_u64)) =
                        (read_u64_le(payload, 1), read_u64_le(payload, 9))
                    else {
                        break;
                    };
                    let (Ok(byte_idx), Ok(del_len)) =
                        (usize::try_from(byte_idx_u64), usize::try_from(del_len_u64))
                    else {
                        break;
                    };
                    ops.push(EditOp::Delete {
                        byte_idx,
                        len: del_len,
                    });
                }
                _ => break,
            }
        }
        Ok(ops)
    }

    pub fn reset(&mut self) -> io::Result<()> {
        ensure_wal_not_symlink(&self.path)?;
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WAL path is not a regular file",
            ));
        }
        self.writer = BufWriter::new(file);
        self.written_bytes = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_wal(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("openpad-plus-wal_{tag}_{nanos}.wal"))
    }

    #[test]
    fn replay_rejects_oom_length_tampered_crc_and_bad_utf8() -> io::Result<()> {
        let p_oom = temp_wal("oom_len");
        let mut raw = Vec::new();
        raw.extend_from_slice(&u32::MAX.to_le_bytes());
        raw.extend_from_slice(&[1, 0, 0, 0, 0]);
        std::fs::write(&p_oom, &raw)?;
        assert!(WalJournal::replay(&p_oom)?.is_empty());
        let _ = std::fs::remove_file(p_oom);

        let p_crc = temp_wal("bad_crc");
        {
            let mut wal = WalJournal::open(&p_crc)?;
            wal.append(&EditOp::Insert {
                byte_idx: 0,
                text: "ok".to_owned(),
            })?;
            wal.append(&EditOp::Insert {
                byte_idx: 2,
                text: "bad".to_owned(),
            })?;
        }
        let mut bytes = std::fs::read(&p_crc)?;
        if let Some(last) = bytes.last_mut() {
            *last ^= 0xFF;
        }
        std::fs::write(&p_crc, &bytes)?;
        let ops = WalJournal::replay(&p_crc)?;
        assert_eq!(
            ops,
            vec![EditOp::Insert {
                byte_idx: 0,
                text: "ok".to_owned()
            }]
        );
        let _ = std::fs::remove_file(p_crc);

        let p_utf8 = temp_wal("bad_utf8");
        let mut payload = vec![1u8];
        payload.extend_from_slice(&0u64.to_le_bytes());
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&[0xFF, 0xFE]);
        let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&payload);
        frame.extend_from_slice(&crc32::checksum(&payload).to_le_bytes());
        std::fs::write(&p_utf8, &frame)?;
        assert!(WalJournal::replay(&p_utf8)?.is_empty());
        let _ = std::fs::remove_file(p_utf8);

        let p_oob = temp_wal("oob");
        {
            let mut wal = WalJournal::open(&p_oob)?;
            wal.append(&EditOp::Insert {
                byte_idx: usize::MAX,
                text: "x".to_owned(),
            })?;
            wal.append(&EditOp::Delete {
                byte_idx: usize::MAX,
                len: 100,
            })?;
        }
        let doc = crate::document::Document::recover("safe", &p_oob)?;
        assert_eq!(doc.as_string(), "safe");
        let _ = std::fs::remove_file(p_oob);
        Ok(())
    }

    #[test]
    fn wal_rejects_directory_and_enforces_size_budget() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "openpad-plus-wal-dir_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir)?;
        assert!(WalJournal::open(&dir).is_err());
        assert!(WalJournal::replay(&dir).is_err());

        let wal_file = dir.join("budget.wal");
        let mut wal = WalJournal::open(&wal_file)?;
        assert!(!wal.can_append((MAX_WAL_FILE_BYTES as usize).saturating_add(1)));
        wal.append(&EditOp::Insert {
            byte_idx: 0,
            text: "hi".to_owned(),
        })?;
        assert!(wal.written_bytes > 0);
        wal.reset()?;
        assert_eq!(wal.written_bytes, 0);

        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }
}
