use crate::document::Document;
use crate::search::build_safe_regex;
use memmap2::Mmap;
use rayon::prelude::*;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const MMAP_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_READ_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SEARCH_FILE_BYTES: u64 = 16 * 1024 * 1024;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns true for Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`).
pub fn is_windows_reserved_name(file_name: &str) -> bool {
    let stem = file_name
        .split('.')
        .next()
        .unwrap_or(file_name)
        .trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn ensure_not_symlink(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to follow symlink path",
                ));
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn validate_file_name(path: &Path) -> io::Result<&str> {
    if path.as_os_str().is_empty() || path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path must be a file",
        ));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty() && *s != "." && *s != ".." && !s.contains(['/', '\\', '\0']))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))?;
    #[cfg(target_os = "windows")]
    if name.contains(':') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file name cannot contain alternate data stream separator ':'",
        ));
    }
    if name.ends_with('.') || name.ends_with(' ') || is_windows_reserved_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file name is reserved or ends with a trailing dot/space",
        ));
    }
    Ok(name)
}

/// Reads file bytes, using `memmap2::Mmap` for files larger than 4 MB.
pub fn read_file_bytes(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = path.as_ref();
    #[cfg(target_os = "windows")]
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && (is_windows_reserved_name(name) || name.contains(':'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot read Windows reserved device name or alternate data stream",
        ));
    }
    let link_meta = ensure_not_symlink(path)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "file does not exist"))?;
    if !link_meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    let canon = fs::canonicalize(path)?;
    let file = File::open(&canon)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    if meta.len() == 0 {
        return Ok(Vec::new());
    }
    if meta.len() > MAX_READ_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds 128 MB safety limit",
        ));
    }
    if meta.len() > MMAP_THRESHOLD_BYTES {
        // SAFETY: `file` is opened read-only on a verified non-empty regular file and the
        // mapping is immediately copied into an owned `Vec<u8>` before being dropped.
        let mmap = unsafe { Mmap::map(&file)? };
        if mmap.len() as u64 > MAX_READ_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file grew beyond 128 MB safety limit during read",
            ));
        }
        Ok(mmap.to_vec())
    } else {
        let mut buf = Vec::with_capacity(meta.len() as usize);
        file.take(MAX_READ_FILE_BYTES + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_READ_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file grew beyond 128 MB safety limit during read",
            ));
        }
        Ok(buf)
    }
}

fn create_unique_temp_file(parent: &Path, base_name: &str) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for attempt in 0..16u32 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(
            ".{base_name}.openpad-plus.{pid}.{nanos}.{seq}.{attempt}.tmp"
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((tmp_path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique temporary file for atomic save",
    ))
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file and rename.
pub fn write_bytes_atomic(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    let file_name = validate_file_name(path)?;
    if let Some(existing) = ensure_not_symlink(path)?
        && !existing.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path is not a regular file",
        ));
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    let canon_parent = fs::canonicalize(parent)?;
    let target_path = canon_parent.join(file_name);
    if let Some(existing) = ensure_not_symlink(&target_path)?
        && !existing.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path is not a regular file",
        ));
    }

    let (tmp_path, mut file) = create_unique_temp_file(&canon_parent, file_name)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Never unlink `target_path` before rename so the original stays intact on failure.
    if let Err(err) = fs::rename(&tmp_path, &target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Atomically writes `doc.as_string()` to `path` and resets its WAL journal.
pub fn save_file_atomic(path: impl AsRef<Path>, doc: &mut Document) -> io::Result<()> {
    let contents = doc.as_string();
    write_bytes_atomic(path, contents.as_bytes())?;
    doc.checkpoint_saved()
}

/// Recursively searches files under `root_dir` in parallel using `rayon` and ReDoS-bounded
/// `fancy_regex`, skipping `target`, `.git`, symlinks, and files larger than 16 MB.
/// Returns `(file_path, 1_based_line_number, matching_line)`.
pub fn find_in_files(
    root_dir: impl AsRef<Path>,
    pattern: &str,
    max_results: usize,
) -> Result<Vec<(PathBuf, usize, String)>, String> {
    if max_results == 0 {
        return Ok(Vec::new());
    }
    let re = build_safe_regex(pattern).map_err(|e| format!("Invalid regex pattern: {e}"))?;
    let mut files = Vec::new();
    collect_files(root_dir.as_ref(), &mut files);

    let per_file: Vec<Vec<(PathBuf, usize, String)>> = files
        .par_iter()
        .map(|path| {
            let Ok(meta) = fs::symlink_metadata(path) else {
                return Vec::new();
            };
            if !meta.is_file() || meta.len() > MAX_SEARCH_FILE_BYTES {
                return Vec::new();
            }
            let Ok(bytes) = read_file_bytes(path) else {
                return Vec::new();
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return Vec::new();
            };
            let mut hits = Vec::new();
            for (idx, line) in text.lines().enumerate() {
                match re.is_match(line) {
                    Ok(true) => {
                        hits.push((path.clone(), idx + 1, line.to_owned()));
                        if hits.len() >= max_results {
                            break;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
            hits
        })
        .collect();

    Ok(per_file.into_iter().flatten().take(max_results).collect())
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if meta.is_dir() {
            if name_str == "target" || name_str == ".git" {
                continue;
            }
            collect_files(&path, out);
        } else if meta.is_file() {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("openpad-plus-io_{tag}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_and_atomic_save_resets_wal() -> io::Result<()> {
        let dir = temp_dir_path("atomic");
        let file_path = dir.join("note.txt");
        let wal_path = dir.join("note.wal");

        let mut doc = Document::recover("", &wal_path)?;
        doc.insert(0, "hello openpad")?;
        save_file_atomic(&file_path, &mut doc)?;

        let bytes = read_file_bytes(&file_path)?;
        assert_eq!(bytes, b"hello openpad");
        // WAL must have been truncated/reset on checkpoint_saved().
        assert_eq!(fs::metadata(&wal_path)?.len(), 0);

        assert!(save_file_atomic(&dir, &mut doc).is_err());

        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn rejects_windows_reserved_and_trailing_dot_names() {
        assert!(is_windows_reserved_name("CON"));
        assert!(is_windows_reserved_name("nul.txt"));
        assert!(is_windows_reserved_name("Com1.log"));
        assert!(!is_windows_reserved_name("console.rs"));

        let dir = temp_dir_path("reserved");
        let wal = dir.join("t.wal");
        let mut doc = Document::recover("x", &wal).unwrap();
        assert!(save_file_atomic(dir.join("CON.txt"), &mut doc).is_err());
        assert!(save_file_atomic(dir.join("note.txt."), &mut doc).is_err());
        assert!(save_file_atomic(dir.join("note.txt "), &mut doc).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn read_large_file_via_mmap() -> io::Result<()> {
        let dir = temp_dir_path("mmap");
        let file_path = dir.join("big.bin");
        let size = (MMAP_THRESHOLD_BYTES as usize) + 1024;
        let data = vec![b'A'; size];
        fs::write(&file_path, &data)?;

        let read_back = read_file_bytes(&file_path)?;
        assert_eq!(read_back.len(), size);
        assert_eq!(read_back[0], b'A');
        assert_eq!(read_back[size - 1], b'A');

        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn find_in_files_skips_target_and_git() {
        let dir = temp_dir_path("search");
        fs::create_dir_all(dir.join("target")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join("a.rs"), "fn needle_one() {}\nfn other() {}\n").unwrap();
        fs::write(dir.join("target/ignored.rs"), "needle_one").unwrap();
        fs::write(dir.join(".git/ignored.txt"), "needle_one").unwrap();

        let hits = find_in_files(&dir, r"needle_\w+", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].1, 1);
        assert!(hits[0].2.contains("needle_one"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn read_empty_file_and_reject_ads_and_symlinks() -> io::Result<()> {
        let dir = temp_dir_path("edge_io");
        let empty = dir.join("empty.txt");
        fs::write(&empty, b"")?;
        assert!(read_file_bytes(&empty)?.is_empty());

        let wal = dir.join("t.wal");
        let mut doc = Document::recover("x", &wal)?;
        assert!(save_file_atomic(dir.join(".."), &mut doc).is_err());

        #[cfg(target_os = "windows")]
        {
            assert!(read_file_bytes(dir.join("note.txt:stream")).is_err());
            assert!(save_file_atomic(dir.join("note.txt:stream"), &mut doc).is_err());
        }

        // Verify symlink rejection when the OS permits symlink creation.
        let target = dir.join("target.txt");
        fs::write(&target, b"secret")?;
        let link = dir.join("link.txt");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, &link).is_ok();
        if linked {
            assert!(read_file_bytes(&link).is_err());
            assert!(write_bytes_atomic(&link, b"overwrite").is_err());
            assert_eq!(fs::read(&target)?, b"secret");
        }

        let _ = fs::remove_dir_all(dir);
        Ok(())
    }
}
