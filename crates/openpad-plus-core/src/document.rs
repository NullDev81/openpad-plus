use crate::undo::UndoTree;
use crate::wal::{EditOp, WalJournal, encoded_frame_len};
use ropey::Rope;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

const COALESCE_WINDOW: Duration = Duration::from_millis(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastEditKind {
    Insert,
    Delete,
}

pub struct Document {
    pub text: Rope,
    wal: Option<WalJournal>,
    undo_tree: UndoTree,
    version: u64,
    last_edit: Option<(LastEditKind, Instant)>,
}

impl Document {
    pub fn recover(base: &str, wal_path: impl AsRef<Path>) -> io::Result<Self> {
        let mut text = Rope::from_str(base);
        let mut version = 1u64;
        for op in WalJournal::replay(&wal_path)? {
            Self::apply_raw(&mut text, &op);
            version = version.wrapping_add(1);
        }
        let wal = WalJournal::open(wal_path)?;
        Ok(Self {
            text,
            wal: Some(wal),
            undo_tree: UndoTree::new(),
            version,
            last_edit: None,
        })
    }

    /// Creates an in-memory document with no WAL file (used when storage is read-only).
    pub fn in_memory(base: &str) -> Self {
        Self {
            text: Rope::from_str(base),
            wal: None,
            undo_tree: UndoTree::new(),
            version: 1,
            last_edit: None,
        }
    }

    pub fn has_wal(&self) -> bool {
        self.wal.is_some()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn as_string(&self) -> String {
        self.text.to_string()
    }

    /// Forces the next edit to open a fresh undo node instead of coalescing.
    pub fn break_undo_group(&mut self) {
        self.last_edit = None;
    }

    /// Inserts `s` at `byte_idx`, coalescing rapid single-character non-newline typing
    /// within a 600ms window into a single undo step.
    pub fn insert(&mut self, byte_idx: usize, s: &str) -> io::Result<()> {
        if !Self::is_char_boundary(&self.text, byte_idx) || s.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let is_single_char = s.chars().count() == 1;
        let has_newline = s.contains('\n') || s.contains('\r');
        let can_coalesce = is_single_char
            && !has_newline
            && self.last_edit.is_some_and(|(k, t)| {
                k == LastEditKind::Insert && now.duration_since(t) <= COALESCE_WINDOW
            });

        let op = EditOp::Insert {
            byte_idx,
            text: s.to_owned(),
        };
        let inverse = EditOp::Delete {
            byte_idx,
            len: s.len(),
        };
        if let Some(wal) = &mut self.wal {
            wal.append(&op)?;
        }
        Self::apply_raw(&mut self.text, &op);

        if can_coalesce && self.undo_tree.try_coalesce_insert(byte_idx, s) {
            self.last_edit = Some((LastEditKind::Insert, now));
        } else {
            self.undo_tree.record(op, inverse);
            self.last_edit = if is_single_char && !has_newline {
                Some((LastEditKind::Insert, now))
            } else {
                None
            };
        }
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Deletes `len` bytes starting at `byte_idx`, coalescing rapid single-character
    /// deletes (Backspace or Delete) within a 600ms window into a single undo step.
    pub fn delete(&mut self, byte_idx: usize, len: usize) -> io::Result<()> {
        let Some(end) = byte_idx.checked_add(len) else {
            return Ok(());
        };
        if len == 0
            || !Self::is_char_boundary(&self.text, byte_idx)
            || !Self::is_char_boundary(&self.text, end)
        {
            return Ok(());
        }
        let start_char = self.text.byte_to_char(byte_idx);
        let end_char = self.text.byte_to_char(end);
        let removed = self.text.slice(start_char..end_char).to_string();
        let is_single_char = removed.chars().count() == 1;
        let has_newline = removed.contains('\n') || removed.contains('\r');
        let now = Instant::now();
        let can_coalesce = is_single_char
            && !has_newline
            && self.last_edit.is_some_and(|(k, t)| {
                k == LastEditKind::Delete && now.duration_since(t) <= COALESCE_WINDOW
            });

        let op = EditOp::Delete { byte_idx, len };
        let inverse = EditOp::Insert {
            byte_idx,
            text: removed.clone(),
        };
        if let Some(wal) = &mut self.wal {
            wal.append(&op)?;
        }
        Self::apply_raw(&mut self.text, &op);

        if can_coalesce && self.undo_tree.try_coalesce_delete(byte_idx, len, &removed) {
            self.last_edit = Some((LastEditKind::Delete, now));
        } else {
            self.undo_tree.record(op, inverse);
            self.last_edit = if is_single_char && !has_newline {
                Some((LastEditKind::Delete, now))
            } else {
                None
            };
        }
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Atomically replaces `byte_idx..byte_idx + del_len` with `insert_text` as ONE single
    /// undo node while writing individual crash-safe ops to the WAL.
    pub fn replace_range(
        &mut self,
        byte_idx: usize,
        del_len: usize,
        insert_text: &str,
    ) -> io::Result<()> {
        let Some(end) = byte_idx.checked_add(del_len) else {
            return Ok(());
        };
        if !Self::is_char_boundary(&self.text, byte_idx) || !Self::is_char_boundary(&self.text, end)
        {
            return Ok(());
        }
        let mut forward = Vec::with_capacity(2);
        let mut inverse = Vec::with_capacity(2);

        let removed = if del_len > 0 {
            let sc = self.text.byte_to_char(byte_idx);
            let ec = self.text.byte_to_char(end);
            self.text.slice(sc..ec).to_string()
        } else {
            String::new()
        };

        if del_len == 0 && insert_text.is_empty() {
            return Ok(());
        }
        let del_op = (del_len > 0).then_some(EditOp::Delete {
            byte_idx,
            len: del_len,
        });
        let ins_op = (!insert_text.is_empty()).then(|| EditOp::Insert {
            byte_idx,
            text: insert_text.to_owned(),
        });

        if let Some(wal) = &mut self.wal {
            let mut total_bytes = 0usize;
            for op in del_op.iter().chain(ins_op.iter()) {
                let len = encoded_frame_len(op).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "WAL edit payload exceeds maximum frame size",
                    )
                })?;
                total_bytes = total_bytes.checked_add(len).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "WAL frame size overflow")
                })?;
            }
            if !wal.can_append(total_bytes) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "WAL journal reached maximum size limit; save the file to reset it",
                ));
            }
            if let Some(op) = &del_op {
                wal.append(op)?;
            }
            if let Some(op) = &ins_op {
                wal.append(op)?;
            }
        }

        if let Some(op) = del_op {
            Self::apply_raw(&mut self.text, &op);
            forward.push(op);
            inverse.push(EditOp::Insert {
                byte_idx,
                text: removed,
            });
        }
        if let Some(op) = ins_op {
            inverse.insert(
                0,
                EditOp::Delete {
                    byte_idx,
                    len: insert_text.len(),
                },
            );
            Self::apply_raw(&mut self.text, &op);
            forward.push(op);
        }

        self.undo_tree.record_batch(forward, inverse);
        self.last_edit = None;
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Replaces the entire buffer atomically as ONE single undo step.
    pub fn replace_all_atomic(&mut self, new_text: &str) -> io::Result<()> {
        let len = self.text.len_bytes();
        self.replace_range(0, len, new_text)
    }

    fn apply_ops_with_wal(&mut self, ops: &[EditOp]) -> io::Result<()> {
        if let Some(wal) = &self.wal {
            let mut total = 0usize;
            for op in ops {
                let len = encoded_frame_len(op).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "WAL edit payload exceeds maximum frame size",
                    )
                })?;
                total = total.checked_add(len).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "WAL frame size overflow")
                })?;
            }
            if !wal.can_append(total) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "WAL journal reached maximum size limit; save the file to reset it",
                ));
            }
        }
        if let Some(wal) = &mut self.wal {
            for op in ops {
                wal.append(op)?;
            }
        }
        for op in ops {
            Self::apply_raw(&mut self.text, op);
        }
        Ok(())
    }

    pub fn undo(&mut self) -> io::Result<bool> {
        if let Some(ops) = self.undo_tree.undo_ops() {
            if let Err(err) = self.apply_ops_with_wal(&ops) {
                let _ = self.undo_tree.redo_ops();
                return Err(err);
            }
            self.last_edit = None;
            self.version = self.version.wrapping_add(1);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn redo(&mut self) -> io::Result<bool> {
        if let Some(ops) = self.undo_tree.redo_ops() {
            if let Err(err) = self.apply_ops_with_wal(&ops) {
                let _ = self.undo_tree.undo_ops();
                return Err(err);
            }
            self.last_edit = None;
            self.version = self.version.wrapping_add(1);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn redo_branch(&mut self, branch_idx: usize) -> io::Result<bool> {
        if let Some(ops) = self.undo_tree.redo_branch_ops(branch_idx) {
            if let Err(err) = self.apply_ops_with_wal(&ops) {
                let _ = self.undo_tree.undo_ops();
                return Err(err);
            }
            self.last_edit = None;
            self.version = self.version.wrapping_add(1);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn can_undo(&self) -> bool {
        self.undo_tree.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.undo_tree.can_redo()
    }

    pub fn undo_tree(&self) -> &UndoTree {
        &self.undo_tree
    }

    pub fn checkpoint_saved(&mut self) -> io::Result<()> {
        if let Some(wal) = &mut self.wal {
            wal.reset()
        } else {
            Ok(())
        }
    }

    fn is_char_boundary(rope: &Rope, byte_idx: usize) -> bool {
        byte_idx <= rope.len_bytes() && rope.char_to_byte(rope.byte_to_char(byte_idx)) == byte_idx
    }

    fn apply_raw(text: &mut Rope, op: &EditOp) {
        match op {
            EditOp::Insert { byte_idx, text: s } if Self::is_char_boundary(text, *byte_idx) => {
                let char_idx = text.byte_to_char(*byte_idx);
                text.insert(char_idx, s);
            }
            EditOp::Delete { byte_idx, len } => {
                if let Some(end) = byte_idx.checked_add(*len)
                    && Self::is_char_boundary(text, *byte_idx)
                    && Self::is_char_boundary(text, end)
                {
                    let start_char = text.byte_to_char(*byte_idx);
                    let end_char = text.byte_to_char(end);
                    text.remove(start_char..end_char);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_wal_path(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("openpad-plus-wal_{tag}_{nanos}.wal"))
    }

    #[test]
    fn ropey_wal_recovery_and_undo() -> io::Result<()> {
        let wal_path = temp_wal_path("ropey_recover");
        {
            let mut doc = Document::recover("héllo", &wal_path)?;
            doc.insert(6, " world")?;
            assert_eq!(doc.as_string(), "héllo world");

            // Mid-char byte offset (inside 'é') must be ignored safely.
            doc.insert(2, "X")?;
            assert_eq!(doc.as_string(), "héllo world");

            assert!(doc.undo()?);
            assert_eq!(doc.as_string(), "héllo");
            doc.insert(6, "!")?;
            assert_eq!(doc.as_string(), "héllo!");
        }

        let recovered = Document::recover("héllo", &wal_path)?;
        assert_eq!(recovered.as_string(), "héllo!");
        let _ = std::fs::remove_file(wal_path);
        Ok(())
    }

    #[test]
    fn ropey_delete_and_redo_branch() -> io::Result<()> {
        let wal_path = temp_wal_path("ropey_branch");
        let mut doc = Document::recover("abc", &wal_path)?;
        doc.delete(1, 1)?;
        assert_eq!(doc.as_string(), "ac");

        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "abc");

        doc.insert(3, "d")?;
        assert_eq!(doc.as_string(), "abcd");

        assert!(doc.undo()?);
        assert!(doc.redo_branch(0)?);
        assert_eq!(doc.as_string(), "ac");
        let _ = std::fs::remove_file(wal_path);
        Ok(())
    }

    #[test]
    fn document_version_increments_on_mutations() -> io::Result<()> {
        let wal_path = temp_wal_path("version");
        let mut doc = Document::recover("ab", &wal_path)?;
        let v0 = doc.version();
        assert!(v0 >= 1);

        doc.insert(2, "c")?;
        let v1 = doc.version();
        assert!(v1 > v0);

        doc.delete(0, 1)?;
        let v2 = doc.version();
        assert!(v2 > v1);

        assert!(doc.undo()?);
        let v3 = doc.version();
        assert!(v3 > v2);

        assert!(doc.redo()?);
        let v4 = doc.version();
        assert!(v4 > v3);

        let _ = std::fs::remove_file(wal_path);
        Ok(())
    }

    #[test]
    fn undo_coalesces_consecutive_typing_and_deletes() -> io::Result<()> {
        let wal_path = temp_wal_path("coalesce");
        let mut doc = Document::recover("", &wal_path)?;
        for (i, ch) in "hello".char_indices() {
            doc.insert(i, &ch.to_string())?;
        }
        assert_eq!(doc.as_string(), "hello");
        // Rapid single-char inserts coalesce into ONE undo step.
        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "");
        assert!(!doc.undo()?);

        assert!(doc.redo()?);
        assert_eq!(doc.as_string(), "hello");

        // Consecutive backspaces coalesce into ONE undo step.
        doc.delete(4, 1)?;
        doc.delete(3, 1)?;
        doc.delete(2, 1)?;
        assert_eq!(doc.as_string(), "he");
        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "hello");

        // Newlines break coalescing.
        doc.insert(5, "\n")?;
        doc.insert(6, "x")?;
        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "hello\n");
        let _ = std::fs::remove_file(wal_path);
        Ok(())
    }

    #[test]
    fn atomic_bulk_replace_undoes_in_one_step() -> io::Result<()> {
        let wal_path = temp_wal_path("atomic_bulk");
        let mut doc = Document::recover("hello world", &wal_path)?;
        doc.replace_range(6, 5, "openpad\nline2\nline3")?;
        assert_eq!(doc.as_string(), "hello openpad\nline2\nline3");

        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "hello world");

        assert!(doc.redo()?);
        assert_eq!(doc.as_string(), "hello openpad\nline2\nline3");

        doc.replace_all_atomic("")?;
        assert_eq!(doc.as_string(), "");
        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "hello openpad\nline2\nline3");

        // Overflowing or mid-char ranges must be ignored cleanly without panicking.
        doc.replace_range(usize::MAX, 5, "boom")?;
        doc.delete(usize::MAX, 5)?;
        assert_eq!(doc.as_string(), "hello openpad\nline2\nline3");

        let _ = std::fs::remove_file(wal_path);
        Ok(())
    }

    #[test]
    fn unicode_emoji_coalesce_and_batch_boundaries() -> io::Result<()> {
        let wal_path = temp_wal_path("emoji");
        let mut doc = Document::recover("a🦀b", &wal_path)?;
        // Mid-emoji byte offsets are ignored cleanly.
        doc.insert(2, "X")?;
        doc.delete(2, 2)?;
        doc.replace_range(2, 3, "Z")?;
        assert_eq!(doc.as_string(), "a🦀b");

        // Valid replacement across emoji + Undo/Redo preserves exact UTF-8.
        doc.replace_range(1, "🦀".len(), "é🚀")?;
        assert_eq!(doc.as_string(), "aé🚀b");
        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "a🦀b");
        assert!(doc.redo()?);
        assert_eq!(doc.as_string(), "aé🚀b");

        let _ = std::fs::remove_file(wal_path);
        Ok(())
    }

    #[test]
    fn in_memory_document_edits_and_undoes_without_wal() -> io::Result<()> {
        let mut doc = Document::in_memory("start");
        assert!(!doc.has_wal());
        doc.insert(5, " ok")?;
        assert_eq!(doc.as_string(), "start ok");
        doc.replace_range(0, 5, "end")?;
        assert_eq!(doc.as_string(), "end ok");
        assert!(doc.undo()?);
        assert_eq!(doc.as_string(), "start ok");
        assert!(doc.redo()?);
        assert_eq!(doc.as_string(), "end ok");
        doc.checkpoint_saved()?;
        Ok(())
    }
}
