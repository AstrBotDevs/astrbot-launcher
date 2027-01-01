//! Graceful shutdown and PID-reuse-safe forced termination.

use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::Stdio;
#[cfg(target_os = "windows")]
use std::time::Duration;

#[cfg(not(unix))]
use crate::error::AppError;
use crate::error::Result;

use super::identity::prepare_signal;
#[cfg(target_os = "windows")]
use super::identity::{
    can_signal_expected_process, executable_paths_match, normalize_executable_path,
};
#[cfg(unix)]
use super::libc_api;
#[cfg(target_os = "windows")]
use super::spawn::{configure_spawn, configure_spawn_std};
#[cfg(target_os = "windows")]
use super::win_api;

/// Maximum time to wait for the single-binary `__ctrlc` helper before falling back.
#[cfg(target_os = "windows")]
const CTRLC_HELPER_TIMEOUT: Duration = Duration::from_secs(5);

/// Sends CTRL+C via the single-binary `__ctrlc` helper, falling back to
/// `TerminateProcess` if the helper fails or times out.
///
/// The helper takes the `instance_id` (not a raw PID) and asks the daemon
/// over local IPC which process currently backs the instance, so the
/// "does this process belong to this project" decision stays daemon-side.
#[cfg(target_os = "windows")]
async fn graceful_signal_windows(
    instance_id: &str,
    pid: u32,
    allowlist: &[PathBuf],
    options: &ShutdownOptions<'_>,
) -> Result<()> {
    log::debug!("Sending graceful CTRL+C to instance {instance_id} (PID {pid})");

    let helper_result = spawn_and_wait_ctrlc_helper(instance_id, options).await;
    if let Err(reason) = helper_result {
        log::warn!(
            "Graceful CTRL+C helper failed for instance {instance_id} (PID {pid}) ({reason}); falling back to TerminateProcess"
        );
        // Re-verify identity before falling back to hard termination.
        if can_signal_expected_process(pid, allowlist) {
            win_api::terminate_process(pid)?;
        }
    }

    Ok(())
}

#[cfg(target_os = "windows")]
async fn spawn_and_wait_ctrlc_helper(
    instance_id: &str,
    options: &ShutdownOptions<'_>,
) -> std::result::Result<(), String> {
    let fallback;
    let helper_exe = match options.helper_exe {
        Some(exe) => exe,
        None => {
            fallback = crate::daemon::launcher::DaemonLauncher::current_exe()
                .map_err(|e| e.to_string())?;
            fallback.exe()
        }
    };

    let mut cmd = tokio::process::Command::new(helper_exe);
    cmd.arg("--data-dir")
        .arg(options.data_root)
        .arg("__ctrlc")
        .arg(instance_id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_spawn(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn ctrlc helper: {e}"))?;

    match tokio::time::timeout(CTRLC_HELPER_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!("ctrlc helper exited with {status}")),
        Ok(Err(e)) => Err(format!("failed waiting for ctrlc helper: {e}")),
        Err(_) => {
            let _ = child.start_kill();
            Err(format!(
                "ctrlc helper timed out after {}s",
                CTRLC_HELPER_TIMEOUT.as_secs()
            ))
        }
    }
}

/// Re-broadcast `CTRL_C_EVENT` to every process attached to the CURRENT
/// console, temporarily ignoring the event for the calling process itself.
///
/// Used by foreground (`astr run`) shutdown forwarding: the child shares the
/// caller's console and already received the user's Ctrl+C directly, so this
/// only covers the edge where the event fired before the child attached its
/// handler. Foreground runs are not daemon-managed, so the daemon-backed
/// `__ctrlc` helper cannot be used there. The caller must have verified
/// process identity beforehand (see [`can_signal_expected_process`]).
#[cfg(target_os = "windows")]
pub fn broadcast_console_ctrl_c() -> Result<()> {
    use windows::Win32::System::Console::{
        CTRL_C_EVENT, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
    };

    unsafe {
        SetConsoleCtrlHandler(None, true)
            .map_err(|e| AppError::process(format!("SetConsoleCtrlHandler(ignore) failed: {e}")))?;
        let broadcast = GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0);
        // Restore before returning so a later console Ctrl+C keeps working.
        let _ = SetConsoleCtrlHandler(None, false);
        broadcast
            .map_err(|e| AppError::process(format!("GenerateConsoleCtrlEvent failed: {e}")))?;
    }
    Ok(())
}

/// Options controlling graceful shutdown signaling.
#[derive(Debug, Clone, Copy)]
pub struct ShutdownOptions<'a> {
    pub data_root: &'a Path,
    /// Explicit `astr` binary for the Windows `__ctrlc` helper; defaults to `current_exe()`.
    pub helper_exe: Option<&'a Path>,
}

/// Only for the owner of a direct, unreaped child in its own process group.
/// Rediscovered PIDs must go through the executable identity checks instead.
#[cfg(unix)]
pub(crate) fn signal_child_group(pid: u32, force: bool) -> Result<()> {
    libc_api::signal_checked(pid, if force { libc::SIGKILL } else { libc::SIGINT })
}

/// Send a graceful shutdown signal to a verified process.
#[cfg(unix)]
fn graceful_signal_unix(pid: u32) -> Result<()> {
    log::debug!("Sending SIGINT to process group / PID {pid}");
    libc_api::signal_checked(pid, libc::SIGINT)
}

/// Send a graceful shutdown signal to `pid` after verifying its executable
/// identity against `expected_exe` / `allowed_executables`.
///
/// `instance_id` identifies the daemon-managed instance and is forwarded to
/// the Windows `__ctrlc` helper, which resolves the live PID from the daemon
/// over local IPC. On Unix it is unused (the supervisor-verified PID is
/// signaled directly).
///
/// The caller (supervisor) owns the shutdown deadline and should call
/// [`force_kill`] if the process does not exit in time.
pub async fn graceful_shutdown(
    instance_id: &str,
    pid: u32,
    expected_exe: &Path,
    allowed_executables: &[PathBuf],
    options: &ShutdownOptions<'_>,
) -> Result<()> {
    let Some(allowlist) = prepare_signal(pid, expected_exe, allowed_executables)? else {
        log::debug!("Process {pid} is not alive, skipping graceful shutdown");
        return Ok(());
    };

    #[cfg(target_os = "windows")]
    {
        graceful_signal_windows(instance_id, pid, &allowlist, options).await
    }
    #[cfg(unix)]
    {
        let _ = (instance_id, allowlist, options);
        graceful_signal_unix(pid)
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = (instance_id, allowlist, options);
        Err(AppError::process(
            "graceful_shutdown is unsupported on this platform",
        ))
    }
}

/// Forcefully terminate `pid` (and its process tree/group) after verifying its
/// executable identity against `expected_exe` / `allowed_executables`.
pub async fn force_kill(
    pid: u32,
    expected_exe: &Path,
    allowed_executables: &[PathBuf],
) -> Result<()> {
    let Some(allowlist) = prepare_signal(pid, expected_exe, allowed_executables)? else {
        log::debug!("Process {pid} is not alive, skipping force kill");
        return Ok(());
    };

    #[cfg(target_os = "windows")]
    {
        force_kill_windows(pid, &allowlist).await
    }
    #[cfg(unix)]
    {
        let _ = allowlist;
        log::warn!("Force killing PID {pid} (and process group)");
        libc_api::signal_checked(pid, libc::SIGKILL)
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = allowlist;
        Err(AppError::process(
            "force_kill is unsupported on this platform",
        ))
    }
}

/// Kill the process tree via `taskkill /T /F` and guarantee the root process
/// is terminated via `TerminateProcess` on a pinned, identity-verified handle.
#[cfg(target_os = "windows")]
async fn force_kill_windows(pid: u32, allowlist: &[PathBuf]) -> Result<()> {
    let allowlist = allowlist.to_vec();
    tokio::task::spawn_blocking(move || force_kill_windows_blocking(pid, &allowlist))
        .await
        .map_err(|e| AppError::process(format!("Force kill task failed: {e}")))?
}

/// Blocking implementation so the pinned `Owned<HANDLE>` (`!Send`) never
/// crosses a `.await` point on the Tokio executor.
#[cfg(target_os = "windows")]
fn force_kill_windows_blocking(pid: u32, allowlist: &[PathBuf]) -> Result<()> {
    let process_handle = match win_api::open_process_for_terminate(pid) {
        Ok(handle) => handle,
        Err(e) => {
            if !win_api::is_process_alive(pid) {
                return Ok(());
            }
            return Err(e);
        }
    };

    // Verify the executable on the pinned handle itself so PID reuse between
    // the initial check and termination cannot redirect the kill.
    let handle_matches = win_api::get_process_executable_path_from_handle(*process_handle)
        .map(|actual| {
            let actual = normalize_executable_path(&actual);
            allowlist.iter().any(|allowed| {
                !allowed.as_os_str().is_empty()
                    && executable_paths_match(&normalize_executable_path(allowed), &actual)
            })
        })
        .unwrap_or(false);

    if !handle_matches {
        return Err(AppError::process(format!(
            "Refusing to terminate PID {pid}: executable could not be verified on process handle"
        )));
    }

    if !win_api::is_process_handle_alive(*process_handle) {
        return Ok(());
    }

    log::warn!("Force killing PID {pid} (taskkill tree + TerminateProcess)");

    // Run taskkill while the root PID is still alive so `/T` can enumerate and
    // kill the whole tree; TerminateProcess below cleans up any survivor.
    let pid_arg = pid.to_string();
    let mut taskkill_cmd = std::process::Command::new("taskkill");
    taskkill_cmd
        .args(["/PID", pid_arg.as_str(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_spawn_std(&mut taskkill_cmd);

    let taskkill_error = match taskkill_cmd.output() {
        Ok(output) if output.status.success() => None,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = stderr.trim();
            let detail = if detail.is_empty() {
                stdout.trim()
            } else {
                detail
            };
            Some(format!(
                "taskkill failed for PID {pid}: {}",
                if detail.is_empty() {
                    "(no output)"
                } else {
                    detail
                }
            ))
        }
        Err(e) => Some(format!("Failed to run taskkill: {e}")),
    };

    // Give taskkill a brief window to finish asynchronous process teardown.
    for _ in 0..10 {
        if !win_api::is_process_handle_alive(*process_handle) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    if let Some(detail) = &taskkill_error {
        log::warn!("{detail}; falling back to TerminateProcess for PID {pid}");
    }

    win_api::terminate_process_handle(*process_handle, pid).map_err(|e| {
        if let Some(tk_err) = &taskkill_error {
            AppError::process(format!("{tk_err}; additionally {e}"))
        } else {
            e
        }
    })
}
