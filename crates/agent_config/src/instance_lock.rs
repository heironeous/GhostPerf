//! Single-instance guard and companion PID helpers (`agent.lock`, `tray.lock`,
//! `ui.lock`, `overlay.lock`).
//!
//! Shared across all GhostPerf roles so that running everything from a single
//! `GhostPerf.exe` binary still lets each role enforce single-instance startup
//! and detect whether another role is currently alive — without relying on
//! process image names (which are all `GhostPerf.exe`).
//!
//! An OS file lock rather than a PID file alone because the OS drops the lock
//! the moment the holder exits, however it exits (including a crash or
//! `taskkill /F`), so there's no stale state to detect or clean up. Companion
//! `.pid` files are separate from `.lock` files because Windows file locks are
//! mandatory and block other processes from reading a locked file.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// Acquires an exclusive, non-blocking lock on `path`. The lock is held for as
/// long as the returned `File` is alive, so the caller keeps it for the life of
/// the process. `None` means another instance already holds it.
pub fn acquire_instance_lock(path: &Path) -> std::io::Result<Option<File>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Returns `true` if another process currently holds the OS lock on `path`.
/// Never creates `path` if it does not already exist.
pub fn is_instance_lock_held(path: &Path) -> std::io::Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let file = match OpenOptions::new().write(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        Ok(()) => {
            // Immediately release the probe lock.
            drop(file);
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

pub fn lock_file_path(role: &str) -> PathBuf {
    crate::data_dir().join(format!("{role}.lock"))
}

pub fn pid_file_path(role: &str) -> PathBuf {
    crate::data_dir().join(format!("{role}.pid"))
}

pub fn write_pid_file(path: &Path, pid: u32) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{pid}\n"))
}

pub fn read_pid_file(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub fn remove_pid_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ghostperf-instance-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn second_acquire_fails_until_first_is_released() {
        let dir = test_dir("acquire");
        let path = dir.join("instance.lock");

        assert!(!is_instance_lock_held(&path).unwrap());

        let first = acquire_instance_lock(&path).unwrap();
        assert!(first.is_some(), "first instance should get the lock");
        assert!(
            is_instance_lock_held(&path).unwrap(),
            "probe must report lock as held"
        );
        // Separate handle, as a second process would have — locks are
        // per-handle on Windows and per-open-file-description on Linux, so
        // this exercises the real contention path within one test process.
        assert!(
            acquire_instance_lock(&path).unwrap().is_none(),
            "second instance must be refused"
        );

        drop(first);
        assert!(
            !is_instance_lock_held(&path).unwrap(),
            "probe must report lock free once released"
        );
        assert!(
            acquire_instance_lock(&path).unwrap().is_some(),
            "lock should be free again once the first instance exits"
        );
    }

    #[test]
    fn pid_file_roundtrips_and_removes_cleanly() {
        let dir = test_dir("pid");
        let path = dir.join("ui.pid");

        assert_eq!(read_pid_file(&path), None);
        write_pid_file(&path, 4242).unwrap();
        assert_eq!(read_pid_file(&path), Some(4242));
        remove_pid_file(&path).unwrap();
        assert_eq!(read_pid_file(&path), None);
        // Removing a missing file is a no-op.
        remove_pid_file(&path).unwrap();
    }
}
