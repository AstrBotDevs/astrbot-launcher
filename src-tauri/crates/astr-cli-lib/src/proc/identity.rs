//! PID-reuse-safe process identity resolution and executable allowlist checks.

use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};

#[cfg(unix)]
use super::libc_api;
#[cfg(target_os = "windows")]
use super::win_api;

#[cfg(unix)]
pub use super::libc_api::JobGuard;
#[cfg(target_os = "windows")]
pub use super::win_api::JobGuard;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutablePathMatch {
    Match,
    Mismatch,
    Unknown,
}

/// Check if a process is alive by PID.
#[cfg(target_os = "windows")]
pub fn is_process_alive(pid: u32) -> bool {
    win_api::is_process_alive(pid)
}

/// Check if a process is alive by PID.
#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
    let Ok(raw_pid) = libc_api::to_pid_t(pid) else {
        return false;
    };
    libc_api::is_process_alive(raw_pid)
}

#[cfg(not(any(target_os = "windows", unix)))]
pub(crate) fn is_process_alive(_pid: u32) -> bool {
    false
}

/// Only positive evidence of absence can confirm exit after a wait error.
#[cfg(unix)]
pub(crate) fn pid_is_absent(pid: u32) -> bool {
    let Ok(pid) = libc_api::to_pid_t(pid) else {
        return false;
    };
    pid > 0 && libc_api::kill(pid, 0).is_err_and(|e| e.raw_os_error() == Some(libc::ESRCH))
}

/// Normalize an executable path before storing or comparing.
pub(crate) fn normalize_executable_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Resolve executable path for a process PID and normalize it for comparisons.
pub fn resolve_process_executable_path(pid: u32) -> Option<PathBuf> {
    get_process_executable_path(pid).map(|path| normalize_executable_path(&path))
}

#[cfg(target_os = "windows")]
fn get_process_executable_path(pid: u32) -> Option<PathBuf> {
    win_api::get_process_executable_path(pid)
}

#[cfg(unix)]
fn get_process_executable_path(pid: u32) -> Option<PathBuf> {
    libc_api::get_process_executable_path(pid)
}

#[cfg(not(any(target_os = "windows", unix)))]
fn get_process_executable_path(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "windows")]
pub(crate) fn normalize_windows_path_for_compare(path: &Path) -> String {
    let value = path.to_string_lossy().replace('/', "\\");
    let value = value.strip_prefix(r"\\?\").unwrap_or(&value);
    value.to_ascii_lowercase()
}

#[cfg(target_os = "windows")]
pub(crate) fn executable_paths_match(expected: &Path, actual: &Path) -> bool {
    normalize_windows_path_for_compare(expected) == normalize_windows_path_for_compare(actual)
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn executable_paths_match(expected: &Path, actual: &Path) -> bool {
    expected == actual
}

fn check_executable_path_match(pid: u32, expected_executable_path: &Path) -> ExecutablePathMatch {
    let Some(actual) =
        get_process_executable_path(pid).map(|path| normalize_executable_path(&path))
    else {
        return ExecutablePathMatch::Unknown;
    };

    let expected = normalize_executable_path(expected_executable_path);
    if executable_paths_match(&expected, &actual) {
        ExecutablePathMatch::Match
    } else {
        ExecutablePathMatch::Mismatch
    }
}

fn check_executable_allowlist_match(
    pid: u32,
    allowed_executables: &[PathBuf],
) -> ExecutablePathMatch {
    let Some(actual) =
        get_process_executable_path(pid).map(|path| normalize_executable_path(&path))
    else {
        return ExecutablePathMatch::Unknown;
    };

    let matched = allowed_executables.iter().any(|allowed| {
        if allowed.as_os_str().is_empty() {
            return false;
        }
        let expected = normalize_executable_path(allowed);
        executable_paths_match(&expected, &actual)
    });

    if matched {
        ExecutablePathMatch::Match
    } else {
        ExecutablePathMatch::Mismatch
    }
}

/// Monitoring semantics:
/// - `PID alive + Match` => alive
/// - `PID alive + Unknown` => alive (avoid false negatives from transient query failures)
/// - `PID alive + Mismatch` => not alive (possible PID reuse)
pub fn is_expected_process_alive(pid: u32, expected_exe: &Path) -> bool {
    if !is_process_alive(pid) {
        return false;
    }

    match check_executable_path_match(pid, expected_exe) {
        ExecutablePathMatch::Match => true,
        ExecutablePathMatch::Mismatch => false,
        ExecutablePathMatch::Unknown => {
            log::warn!(
                "Failed to resolve executable path for PID {pid}, treating as alive for monitoring"
            );
            true
        }
    }
}

/// Signal semantics (PID reuse protection):
/// - only `PID alive + executable in allowlist` is allowed
/// - an empty allowlist denies signaling
/// - `Unknown` and `Mismatch` both deny signaling
pub fn can_signal_expected_process(pid: u32, allowed_executables: &[PathBuf]) -> bool {
    if allowed_executables.is_empty() || !is_process_alive(pid) {
        return false;
    }

    match check_executable_allowlist_match(pid, allowed_executables) {
        ExecutablePathMatch::Match => true,
        ExecutablePathMatch::Mismatch => false,
        ExecutablePathMatch::Unknown => {
            log::warn!(
                "Failed to resolve executable path for PID {pid}, skipping signal for safety"
            );
            false
        }
    }
}

/// Build the effective signal allowlist. `expected_exe` is always included so
/// shutdown remains guarded even when the caller passes an empty slice.
pub(crate) fn build_signal_allowlist(
    expected_exe: &Path,
    allowed_executables: &[PathBuf],
) -> Vec<PathBuf> {
    let mut allowlist = Vec::with_capacity(allowed_executables.len() + 1);
    if !expected_exe.as_os_str().is_empty() {
        allowlist.push(expected_exe.to_path_buf());
    }
    for exe in allowed_executables {
        if exe.as_os_str().is_empty() {
            continue;
        }
        if !allowlist.iter().any(|existing| existing == exe) {
            allowlist.push(exe.clone());
        }
    }
    allowlist
}

/// Verify PID reuse protection before signaling.
///
/// Returns `Ok(None)` if the process has already exited, `Ok(Some(allowlist))`
/// if the live process identity is verified, or `Err` if the PID is alive but
/// its executable does not match the expected/allowed executables.
pub(super) fn prepare_signal(
    pid: u32,
    expected_exe: &Path,
    allowed_executables: &[PathBuf],
) -> Result<Option<Vec<PathBuf>>> {
    if !is_process_alive(pid) {
        return Ok(None);
    }

    let allowlist = build_signal_allowlist(expected_exe, allowed_executables);
    if !can_signal_expected_process(pid, &allowlist) {
        return Err(AppError::process(format!(
            "Refusing to signal PID {pid}: executable does not match expected process {}",
            expected_exe.display()
        )));
    }

    Ok(Some(allowlist))
}
