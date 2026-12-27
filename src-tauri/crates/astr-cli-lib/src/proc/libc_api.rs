//! Unix libc helpers for process supervision and inspection.

#[cfg(target_os = "linux")]
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;
use std::process::Stdio;

use crate::error::{AppError, Result};

/// Zero-sized no-op Job Object guard on Unix.
///
/// Unix process trees are supervised via dedicated process groups
/// (`process_group(0)` at spawn time) and `killpg`, so no kernel handle is needed.
#[derive(Debug, Clone, Copy, Default)]
pub struct JobGuard;

impl JobGuard {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }

    /// No-op on Unix: process-tree supervision uses process groups and
    /// `killpg`, not job objects.
    pub fn assign_child(&self, _child: &std::process::Child) -> Result<()> {
        Ok(())
    }
}

pub fn to_pid_t(pid: u32) -> io::Result<libc::pid_t> {
    i32::try_from(pid).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("pid {pid} out of range for pid_t"),
        )
    })
}

/// Check if a process exists without sending a signal.
///
/// `kill(pid, 0)` returns:
/// - 0: process exists and we can signal it
/// - EPERM: process exists but we don't have permission to signal it
/// - ESRCH: no such process
pub fn is_process_alive(pid: libc::pid_t) -> bool {
    if pid <= 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        true
    } else {
        matches!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM))
    }
}

pub fn kill(pid: libc::pid_t, sig: libc::c_int) -> io::Result<()> {
    let rc = unsafe { libc::kill(pid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn killpg(pgid: libc::pid_t, sig: libc::c_int) -> io::Result<()> {
    let rc = unsafe { libc::killpg(pgid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Send `sig` to the process group led by `pid` (created via `process_group(0)`),
/// falling back to signalling `pid` directly if group delivery fails.
///
/// Intentionally calls `killpg(pid, ...)` rather than `killpg(getpgid(pid), ...)`:
/// an adopted process whose pgid belongs to a parent shell must never cause us
/// to signal that parent group.
pub fn signal_group_or_pid(pid: u32, sig: libc::c_int) -> io::Result<()> {
    let raw_pid = to_pid_t(pid)?;
    match killpg(raw_pid, sig) {
        Ok(()) => Ok(()),
        Err(pg_err) => match kill(raw_pid, sig) {
            Ok(()) => Ok(()),
            Err(kill_err) if kill_err.raw_os_error() == Some(libc::ESRCH) => Err(kill_err),
            Err(kill_err) => Err(io::Error::new(
                kill_err.kind(),
                format!("killpg({raw_pid}) failed ({pg_err}); kill({raw_pid}) failed ({kill_err})"),
            )),
        },
    }
}

/// Send a signal to a process and its group, mapping `ESRCH` (already exited)
/// to `Ok(())` and all other failures to `AppError`.
pub fn signal_checked(pid: u32, sig: libc::c_int) -> Result<()> {
    match signal_group_or_pid(pid, sig) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(()),
        Err(e) => Err(AppError::process(format!(
            "Failed to send signal {sig} to PID {pid} (and process group): {e}"
        ))),
    }
}

#[cfg(target_os = "linux")]
pub fn get_process_executable_path(pid: u32) -> Option<PathBuf> {
    let proc_exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let path = fs::read_link(proc_exe).ok()?;

    // Trim garbage after NUL (readlink may include trailing junk).
    let s = path.to_string_lossy();
    let s = s.split('\0').next().unwrap_or("");
    let s = s.strip_suffix(" (deleted)").unwrap_or(s);
    if s.is_empty() {
        return None;
    }

    Some(PathBuf::from(s))
}

#[cfg(target_os = "macos")]
pub fn get_process_executable_path(pid: u32) -> Option<PathBuf> {
    let raw_pid = to_pid_t(pid).ok()?;
    match libproc::proc_pid::pidpath(raw_pid) {
        Ok(path) if !path.is_empty() => Some(PathBuf::from(path)),
        _ => None,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn get_process_executable_path(_pid: u32) -> Option<PathBuf> {
    None
}

/// Parse `/proc/net/tcp` or `/proc/net/tcp6` and collect socket inodes in
/// `TCP_LISTEN` (`0A`) state bound to `port`.
#[cfg(target_os = "linux")]
fn collect_listen_inodes(proc_net_file: &Path, port: u16, inodes: &mut HashSet<u64>) -> bool {
    let Ok(content) = fs::read_to_string(proc_net_file) else {
        return false;
    };

    for line in content.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let _sl = fields.next();
        let Some(local_addr) = fields.next() else {
            continue;
        };
        let _rem_addr = fields.next();
        let Some(state) = fields.next() else {
            continue;
        };
        if state != "0A" {
            continue;
        }
        let Some((_, port_hex)) = local_addr.rsplit_once(':') else {
            continue;
        };
        let Ok(local_port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        if local_port != port {
            continue;
        }
        // Fields: sl(0) local(1) rem(2) st(3) tx:rx(4) tr:tm(5) retr(6) uid(7) timeout(8) inode(9)
        if let Some(inode) = fields.nth(5).and_then(|s| s.parse::<u64>().ok()) {
            inodes.insert(inode);
        }
    }
    true
}

#[cfg(target_os = "linux")]
fn find_pids_by_socket_inodes(inodes: &HashSet<u64>) -> Vec<u32> {
    let mut pids = Vec::new();
    if inodes.is_empty() {
        return pids;
    }

    let wanted: Vec<String> = inodes
        .iter()
        .map(|inode| format!("socket:[{inode}]"))
        .collect();
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return pids;
    };

    for entry in proc_entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(fd_dir) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(target) = fs::read_link(fd.path()) else {
                continue;
            };
            let target_str = target.to_string_lossy();
            if wanted.iter().any(|w| w == target_str.as_ref()) {
                pids.push(pid);
                break;
            }
        }
    }
    pids
}

/// Best-effort lookup via `lsof` (used on macOS and as a fallback elsewhere).
fn find_pids_via_lsof(port: u16) -> Vec<u32> {
    let port_arg = format!("-iTCP:{port}");
    let output = std::process::Command::new("lsof")
        .args(["-nP", port_arg.as_str(), "-sTCP:LISTEN", "-t"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();

    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .filter(|&pid| pid != 0)
        .collect()
}

/// Find candidate PIDs listening on `port` (unfiltered by executable).
pub fn find_pids_on_port(port: u16) -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut inodes = HashSet::new();
        let tcp_ok = collect_listen_inodes(Path::new("/proc/net/tcp"), port, &mut inodes);
        let tcp6_ok = collect_listen_inodes(Path::new("/proc/net/tcp6"), port, &mut inodes);
        if tcp_ok || tcp6_ok {
            let mut pids = find_pids_by_socket_inodes(&inodes);
            pids.sort_unstable();
            pids.dedup();
            return pids;
        }
    }

    let mut pids = find_pids_via_lsof(port);
    pids.sort_unstable();
    pids.dedup();
    pids
}
