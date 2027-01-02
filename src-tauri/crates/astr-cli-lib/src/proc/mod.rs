//! Low-level OS process control primitives.
//!
//! Provides PID-reuse-safe process identification, port inspection, spawn
//! configuration, Windows Job Object lifetime guards, graceful/forced process
//! termination, the single-binary `__ctrlc` console helper (daemon-resolved,
//! instance-ID based), and Windows Restart Manager file-lock checks.

mod control;
mod ctrlc;
mod identity;
#[cfg(unix)]
mod libc_api;
mod lock_check;
mod port;
mod spawn;
#[cfg(test)]
#[allow(clippy::expect_used)] // Tests panic on failed setup/assertions for clear diagnostics.
mod tests;
#[cfg(target_os = "windows")]
mod win_api;

#[cfg(target_os = "windows")]
pub use control::broadcast_console_ctrl_c;
#[cfg(unix)]
pub(crate) use control::signal_child_group;
pub use control::{ShutdownOptions, force_kill, graceful_shutdown};
pub use ctrlc::run_ctrlc_helper;
#[cfg(unix)]
pub(crate) use identity::pid_is_absent;
pub use identity::{
    JobGuard, can_signal_expected_process, is_expected_process_alive, is_process_alive,
    resolve_process_executable_path,
};
pub use lock_check::ensure_target_files_unlocked;
pub use port::{check_port_available, find_available_port, find_pids_listening_on_port};
pub use spawn::{configure_spawn, configure_spawn_std, is_windows_no_window_flag};
#[cfg(target_os = "windows")]
pub use win_api::spawn_detached_with_log;
