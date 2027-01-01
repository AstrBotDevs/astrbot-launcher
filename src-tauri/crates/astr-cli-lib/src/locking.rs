//! Cross-process advisory file locks backed by the OS.
//!
//! Locks are released automatically by the operating system when the holding
//! process exits — including crashes — so a stale lock file can never wedge a
//! resource. The `.lock` file itself may stay on disk indefinitely; only the
//! OS lock state answers "is this resource held". The lock carries no owner
//! metadata: other processes only need to know *whether* a resource is busy,
//! never who holds it, since when, or why.

#[cfg(unix)]
mod child;

use std::fs::{File, OpenOptions, TryLockError};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::error::{AppError, ErrorKind, Result};
use crate::paths::Paths;

/// RAII guard for a cross-process exclusive file lock.
///
/// Closing the file handle releases the lock, so the guard deliberately has
/// no explicit `Drop` implementation and no metadata bookkeeping: the guard
/// (or the whole process) going away *is* the release.
#[derive(Debug)]
pub struct FileLock {
    file: File,
    path: PathBuf,
}

impl FileLock {
    /// Acquire the exclusive lock, waiting up to `timeout`.
    ///
    /// Intended for short internal critical sections: manifest/config
    /// read-modify-write, download serialization, daemon startup
    /// coordination, daemon restore. User-facing instance operations should
    /// prefer [`Self::try_acquire`] so conflicts fail fast instead of waiting.
    pub fn acquire(paths: &Paths, name: &str, timeout: Duration) -> Result<Self> {
        let guard = Self::open(paths, name)?;
        let deadline = Instant::now() + timeout;
        let mut logged_wait = false;
        loop {
            match guard.try_lock() {
                Ok(()) => return Ok(guard),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(AppError::new(
                            ErrorKind::InstanceBusy,
                            format!(
                                "Resource '{name}' is locked by another process (timed out after {timeout:?})"
                            ),
                        ));
                    }
                    if !logged_wait {
                        log::info!("Waiting for lock '{name}' to be released...");
                        logged_wait = true;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(TryLockError::Error(e)) => {
                    return Err(AppError::io(format!(
                        "Failed to acquire lock {}: {e}",
                        guard.path.display()
                    )));
                }
            }
        }
    }

    /// Try to acquire the exclusive lock once, failing immediately with
    /// [`ErrorKind::InstanceBusy`] when the resource is held. This is the
    /// single probe-and-claim step for user-initiated instance operations:
    /// one call both detects the conflict and provides the mutual exclusion,
    /// with no separate pre-check.
    pub fn try_acquire(paths: &Paths, name: &str) -> Result<Self> {
        let guard = Self::open(paths, name)?;
        match guard.try_lock() {
            Ok(()) => Ok(guard),
            Err(TryLockError::WouldBlock) => Err(AppError::new(
                ErrorKind::InstanceBusy,
                format!("Resource '{name}' is locked by another process"),
            )),
            Err(TryLockError::Error(e)) => Err(AppError::io(format!(
                "Failed to acquire lock {}: {e}",
                guard.path.display()
            ))),
        }
    }

    /// Single probe-and-claim for an instance resource: acquires
    /// `instance-{id}` and maps a conflict to the unified "instance busy"
    /// hint. Callers never learn (or need) which operation holds the
    /// resource.
    pub fn try_acquire_instance(paths: &Paths, instance_id: &str) -> Result<Self> {
        Self::try_acquire(paths, &format!("instance-{instance_id}")).map_err(|e| {
            if e.kind() == ErrorKind::InstanceBusy {
                AppError::instance_busy(
                    instance_id,
                    format!("Instance '{instance_id}' is busy: {e}"),
                )
            } else {
                e
            }
        })
    }

    /// Separate from the operation lock: a healthy daemon must still be
    /// able to stop or restart the Core while it holds this lock.
    pub(crate) fn core_is_held(paths: &Paths, id: &str) -> Result<bool> {
        Self::is_held(paths, &format!("core-{id}"))
    }

    pub(crate) fn ensure_core_stopped(paths: &Paths, id: &str) -> Result<()> {
        if Self::core_is_held(paths, id)? {
            return Err(AppError::instance_running(id));
        }
        Ok(())
    }

    // A launch spans two locks: the parent holds the ordinary gate,
    // then the direct child takes a process-owned lock before exec.
    fn try_lock(&self) -> std::result::Result<(), TryLockError> {
        self.file.try_lock()?;
        #[cfg(unix)]
        if Self::child_is_running(&self.path).map_err(TryLockError::Error)? {
            self.file.unlock().map_err(TryLockError::Error)?;
            return Err(TryLockError::WouldBlock);
        }
        Ok(())
    }

    #[cfg(unix)]
    fn child_is_running(path: &std::path::Path) -> std::io::Result<bool> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.starts_with("instance-") || name.starts_with("core-") {
            return child::held(path);
        }
        Ok(false)
    }

    /// Non-blocking probe: is the resource currently held?
    ///
    /// A missing lock file means "free"; I/O errors are propagated so callers
    /// never silently mistake a probe failure for an available resource (the
    /// few consumers that must stay safe default to "busy" on error).
    pub fn is_held(paths: &Paths, name: &str) -> Result<bool> {
        let lock_path = paths.locks_dir().join(format!("{name}.lock"));
        let file = match OpenOptions::new().read(true).write(true).open(&lock_path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                #[cfg(unix)]
                return Self::child_is_running(&lock_path)
                    .map_err(|e| AppError::io(format!("Cannot check child lock: {e}")));
                #[cfg(not(unix))]
                return Ok(false);
            }
            Err(e) => {
                return Err(AppError::io(format!(
                    "Cannot inspect lock {}: {e}",
                    lock_path.display()
                )));
            }
        };
        let guard = Self {
            file,
            path: lock_path,
        };
        match guard.try_lock() {
            // Probe handle drops here, immediately releasing the lock again.
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(AppError::io(format!(
                "Cannot check lock {}: {e}",
                guard.path.display()
            ))),
        }
    }

    fn open(paths: &Paths, name: &str) -> Result<Self> {
        let locks_dir = paths.locks_dir();
        std::fs::create_dir_all(&locks_dir)
            .map_err(|e| AppError::io(format!("Failed to create locks dir: {e}")))?;
        let lock_path = locks_dir.join(format!("{name}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| {
                AppError::io(format!("Failed to open lock {}: {e}", lock_path.display()))
            })?;
        Ok(Self {
            file,
            path: lock_path,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn test_paths() -> (tempfile::TempDir, Paths) {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        (temp, paths)
    }

    #[test]
    fn same_resource_cannot_be_double_locked() {
        let (_temp, paths) = test_paths();
        let _first = FileLock::try_acquire(&paths, "res").expect("first acquire");
        let second = FileLock::try_acquire(&paths, "res");
        assert_eq!(second.unwrap_err().kind(), ErrorKind::InstanceBusy);
    }

    #[test]
    fn different_resources_lock_independently() {
        let (_temp, paths) = test_paths();
        let _a = FileLock::try_acquire(&paths, "a").expect("acquire a");
        let _b = FileLock::try_acquire(&paths, "b").expect("acquire b");
    }

    #[test]
    fn lock_is_reacquirable_after_release() {
        let (_temp, paths) = test_paths();
        {
            let _guard = FileLock::try_acquire(&paths, "res").expect("first acquire");
        }
        let _again = FileLock::try_acquire(&paths, "res").expect("re-acquire after drop");
    }

    #[test]
    fn residual_lock_file_does_not_block() {
        let (_temp, paths) = test_paths();
        // Simulate a crashed holder: the .lock file outlives the process that
        // held it. Existence of the file must not read as "occupied".
        std::fs::create_dir_all(paths.locks_dir()).expect("locks dir");
        std::fs::write(paths.locks_dir().join("res.lock"), b"").expect("write residual lock");
        assert!(!FileLock::is_held(&paths, "res").expect("probe residual lock"));
        let _guard = FileLock::try_acquire(&paths, "res").expect("acquire over residual file");
    }

    #[test]
    fn acquire_times_out_with_busy_error() {
        let (_temp, paths) = test_paths();
        let _guard = FileLock::try_acquire(&paths, "res").expect("first acquire");
        let err = FileLock::acquire(&paths, "res", Duration::from_millis(120)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InstanceBusy);
    }

    #[test]
    fn held_probe_reflects_lock_state() {
        let (_temp, paths) = test_paths();
        assert!(!FileLock::is_held(&paths, "res").expect("probe free resource"));
        let _guard = FileLock::try_acquire(&paths, "res").expect("acquire");
        assert!(FileLock::is_held(&paths, "res").expect("probe held resource"));
    }
}
