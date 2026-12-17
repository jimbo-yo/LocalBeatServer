//! Shared-filesystem primitives for multi-instance LocalBeatServer deployments:
//! unique atomic file writes, cross-process directory advisory locks, and cheap
//! file-stamp checks for syncing in-memory caches from disk.

use std::fs::{File, Metadata, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// `(len, mtime_secs, mtime_nanos)` used to detect changed files on disk.
pub type FileStamp = (u64, u64, u32);

pub fn file_stamp(meta: &Metadata) -> FileStamp {
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
    (meta.len(), secs, nanos)
}

/// Atomically writes `bytes` to `target` using a per-process, monotonically
/// numbered temporary file in the same directory, `sync_all()`, and `rename()`.
pub fn atomic_write(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match rename_replace(&tmp, target) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Renames `tmp` over `target`, retrying briefly on Windows `PermissionDenied`
/// caused by concurrent readers or antivirus scans.
pub fn rename_replace(tmp: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        for attempt in 0..5 {
            match std::fs::rename(tmp, target) {
                Ok(()) => return Ok(()),
                Err(e)
                    if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        }
    }
    std::fs::rename(tmp, target)
}

/// Cross-process advisory lock backed by `<dir>/.<name>.lock`.
pub struct DirLock {
    file: Option<File>,
}

impl DirLock {
    pub fn exclusive(dir: &Path, name: &str) -> std::io::Result<Self> {
        let path = lock_path(dir, name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.lock()?;
        Ok(DirLock { file: Some(file) })
    }

    pub fn shared(dir: &Path, name: &str) -> std::io::Result<Self> {
        let path = lock_path(dir, name);
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
        {
            Ok(file) => {
                file.lock_shared()?;
                Ok(DirLock { file: Some(file) })
            }
            // Read-only mount (e.g. `:ro` container volume): try read-only lock if file exists,
            // otherwise proceed lock-free (writers use atomic_write + rename).
            Err(e)
                if e.kind() == std::io::ErrorKind::ReadOnlyFilesystem
                    || e.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                match File::open(&path) {
                    Ok(file) => {
                        let _ = file.lock_shared();
                        Ok(DirLock { file: Some(file) })
                    }
                    Err(_) => Ok(DirLock { file: None }),
                }
            }
            Err(e) => Err(e),
        }
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
        }
    }
}

fn lock_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!(".{name}.lock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn atomic_write_replaces_and_leaves_no_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state.json");
        atomic_write(&target, br#"{"v":1}"#).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), br#"{"v":1}"#);
        atomic_write(&target, br#"{"v":2}"#).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), br#"{"v":2}"#);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    }

    #[test]
    fn dir_lock_serializes_concurrent_writers() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("counter.txt");
        atomic_write(&target, b"0").unwrap();
        let threads = 6;
        let iters = 10;
        let barrier = Arc::new(Barrier::new(threads));
        std::thread::scope(|s| {
            for _ in 0..threads {
                let d = dir.path().to_path_buf();
                let t = target.clone();
                let b = barrier.clone();
                s.spawn(move || {
                    b.wait();
                    for _ in 0..iters {
                        let _lock = DirLock::exclusive(&d, "counter").unwrap();
                        let cur: usize = std::fs::read_to_string(&t).unwrap().trim().parse().unwrap();
                        atomic_write(&t, (cur + 1).to_string().as_bytes()).unwrap();
                    }
                });
            }
        });
        let final_val: usize = std::fs::read_to_string(&target).unwrap().trim().parse().unwrap();
        assert_eq!(final_val, threads * iters);
    }
}
