//! Windows console Ctrl+C helper (`astr __ctrlc <instance-id>`) for
//! daemon-managed Python processes.
//!
//! The helper never decides on its own whether a process is managed by this
//! project: it asks the daemon over local IPC which OS process currently backs
//! the instance, and only signals what the daemon hands back. The daemon is
//! the single source of truth for management; the only check kept here is a
//! mechanical one (the pinned PID must still run the executable the daemon
//! reported) that guards against PID reuse between the IPC reply and the
//! console attach.

use std::path::Path;

use crate::error::{AppError, Result};

/// Entry point for the hidden `__ctrlc <instance-id>` helper subcommand.
///
/// On Windows, resolves the instance's signal target from the daemon over
/// local IPC before attaching to its console and broadcasting `CTRL_C_EVENT`.
#[cfg(not(target_os = "windows"))]
pub async fn run_ctrlc_helper(_instance_id: &str, _data_dir: Option<&Path>) -> Result<()> {
    Err(AppError::process(
        "The __ctrlc console helper is only supported on Windows",
    ))
}

/// Entry point for the hidden `__ctrlc <instance-id>` helper subcommand on Windows.
#[cfg(target_os = "windows")]
pub async fn run_ctrlc_helper(instance_id: &str, data_dir: Option<&Path>) -> Result<()> {
    use std::time::Duration;

    use windows::Win32::System::Console::{
        AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
    };

    let paths = crate::paths::Paths::resolve(data_dir)
        .map_err(|e| AppError::daemon_unavailable(format!("Cannot locate data directory: {e}")))?;

    // Never spawn a daemon just to resolve a signal target: with no daemon
    // running there is no daemon-managed process to signal either.
    let mut client = crate::ipc::DaemonClient::connect_existing(&paths)
        .await?
        .ok_or_else(|| AppError::daemon_unavailable("Daemon is not running"))?;

    // The daemon exclusively validates that the instance is managed here; it
    // refuses (InstanceNotRunning) unless it actively supervises a live
    // process for this instance.
    let target = client.signal_target(instance_id).await?;
    drop(client);

    // Pin the reported PID and confirm it still is the process the daemon
    // meant, so an exited target can never redirect the signal to a reused
    // PID.
    let target_process = VerifiedTarget::open(target.pid, &target.executable_path)?;

    unsafe {
        let _ = FreeConsole();
        AttachConsole(target.pid)
            .map_err(|e| AppError::process(format!("AttachConsole({}) failed: {e}", target.pid)))?;
    }
    let mut console_guard = ConsoleAttachGuard {
        attached: true,
        ignore_ctrl_c: false,
    };

    // Keep the queried process handle open and recheck it after attaching.
    target_process.ensure_alive()?;

    // Ignore CTRL+C in this helper so GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)
    // cannot terminate the helper before the target handles the event.
    unsafe {
        SetConsoleCtrlHandler(None, true)
            .map_err(|e| AppError::process(format!("SetConsoleCtrlHandler failed: {e}")))?;
    }
    console_guard.ignore_ctrl_c = true;

    unsafe {
        GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)
            .map_err(|e| AppError::process(format!("GenerateConsoleCtrlEvent failed: {e}")))?;
    }

    // Give the target's console control handler time to receive the event
    // before detaching from its console.
    std::thread::sleep(Duration::from_millis(200));

    unsafe {
        let _ = SetConsoleCtrlHandler(None, false);
        console_guard.ignore_ctrl_c = false;
        let _ = FreeConsole();
        console_guard.attached = false;
    }

    Ok(())
}

#[cfg(target_os = "windows")]
struct ConsoleAttachGuard {
    attached: bool,
    ignore_ctrl_c: bool,
}

#[cfg(target_os = "windows")]
impl Drop for ConsoleAttachGuard {
    fn drop(&mut self) {
        use windows::Win32::System::Console::{FreeConsole, SetConsoleCtrlHandler};

        unsafe {
            if self.ignore_ctrl_c {
                let _ = SetConsoleCtrlHandler(None, false);
            }
            if self.attached {
                let _ = FreeConsole();
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::path::Path;

    use windows::Win32::Foundation::HANDLE;
    use windows::core::Owned;

    use crate::error::{AppError, Result};
    use crate::proc::identity::{executable_paths_match, normalize_executable_path};
    use crate::proc::win_api::{
        get_process_executable_path_from_handle, is_process_handle_alive, open_process_query,
    };

    #[derive(Debug)]
    pub(super) struct VerifiedTarget(pub(super) Owned<HANDLE>);

    impl VerifiedTarget {
        /// Pin `pid` and verify it still runs `expected_executable` as
        /// reported by the daemon. This is PID-reuse hygiene on the daemon's
        /// answer, not a management decision: whether the process belongs to
        /// this project has already been decided daemon-side.
        pub(super) fn open(pid: u32, expected_executable: &Path) -> Result<Self> {
            // 0 and MAX have special meanings to Windows APIs; never target self.
            if pid == 0 || pid == u32::MAX || pid == std::process::id() {
                return Err(AppError::process(format!("Invalid target PID {pid}")));
            }
            let handle = open_process_query(pid)
                .ok_or_else(|| AppError::process(format!("Cannot open target PID {pid}")))?;
            let target = Self(handle);
            let actual = get_process_executable_path_from_handle(*target.0)
                .map(|path| normalize_executable_path(&path))
                .ok_or_else(|| {
                    AppError::process(format!("Cannot query target executable for PID {pid}"))
                })?;
            if !executable_paths_match(expected_executable, &actual) {
                return Err(AppError::process(format!(
                    "Target PID {pid} no longer runs the daemon-reported executable (possible PID reuse): {}",
                    actual.display()
                )));
            }
            target.ensure_alive()?;
            Ok(target)
        }

        pub(super) fn ensure_alive(&self) -> Result<()> {
            if !is_process_handle_alive(*self.0) {
                return Err(AppError::process("Target process has exited"));
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "windows")]
use imp::VerifiedTarget;

#[cfg(all(test, target_os = "windows"))]
#[allow(clippy::expect_used)]
mod tests {
    use super::imp::VerifiedTarget;
    use crate::error::ErrorKind;

    #[test]
    fn rejects_special_and_self_pids() {
        // Special/self PIDs are rejected before the executable is ever read,
        // so a placeholder path is sufficient here.
        let placeholder = std::path::Path::new("C:\\placeholder\\python.exe");
        for pid in [0, u32::MAX, std::process::id()] {
            let err =
                VerifiedTarget::open(pid, placeholder).expect_err("must reject special/self PID");
            assert_eq!(err.kind(), ErrorKind::Process);
        }
    }

    #[test]
    fn rejects_executable_mismatch() {
        // The current test process is alive but is not the daemon-reported
        // (bogus) executable, mimicking a PID reuse after the daemon reply.
        let bogus = std::path::Path::new("C:\\definitely\\not\\python.exe");
        let err = VerifiedTarget::open(std::process::id(), bogus)
            .expect_err("must reject mismatched executable");
        assert_eq!(err.kind(), ErrorKind::Process);
    }
}
