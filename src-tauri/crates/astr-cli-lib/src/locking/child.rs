//! A traditional POSIX record lock belongs to the process, not the open
//! file description. It survives exec, but forked descendants do not own it.
//! Use a separate inode: flock and fcntl locks can conflict on macOS.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::{io::AsRawFd, process::CommandExt};
use std::path::Path;
use std::process::Command;

use super::FileLock;
use crate::error::{AppError, Result};

fn whole_file() -> libc::flock {
    // SAFETY: flock is a C record of integers. Zero length means through EOF.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    lock
}

pub(super) fn held(path: &Path) -> io::Result<bool> {
    let owner = match OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("owner"))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut lock = whole_file();
    // SAFETY: the descriptor and the writable record both outlive the call.
    if unsafe { libc::fcntl(owner.as_raw_fd(), libc::F_GETLK, &mut lock) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(lock.l_type != libc::F_UNLCK as libc::c_short)
}

impl FileLock {
    /// Caller holds the ordinary flock throughout spawn. The child keeps
    /// that gate until exec and takes its own record lock before releasing
    /// it, so a parent crash during spawn cannot expose an unlocked Core.
    pub(crate) fn guard_child(&self, cmd: &mut Command) -> Result<()> {
        let path = self.path.with_extension("owner");
        let owner = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| AppError::io(format!("Cannot open {}: {e}", path.display())))?;
        let lock = whole_file();
        // SAFETY: only async-signal-safe fcntl and errno access after fork.
        // Keep the ordinary flock descriptor CLOEXEC. Only the child clears
        // CLOEXEC on the separate owner descriptor; never change the parent.
        unsafe {
            cmd.pre_exec(move || {
                let fd = owner.as_raw_fd();
                if libc::fcntl(fd, libc::F_SETLK, &lock) == -1
                    || libc::fcntl(fd, libc::F_SETFD, 0) == -1
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }
}
