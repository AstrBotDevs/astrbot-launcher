//! Minimal process supervisor for the daemon.
//!
//! Supervises child processes purely from a [`LaunchSpec`](crate::runtime::spec::LaunchSpec):
//! spawn, readiness detection, log capture, PID-reuse-safe signaling,
//! self-restart PID rediscovery, graceful/forced stop, and exit monitoring.
//! Never downloads AstrBot, installs Python/uv, or touches instance business config.

pub mod credentials;
pub mod logs;
pub mod monitor;
pub mod run;
pub mod transition;

mod child;
mod launch;
mod lifecycle;
mod state;
mod webui;

use std::time::Duration;

pub use state::Supervisor;

pub const LIVENESS_TIMEOUT_SECS: u64 = 300;
pub const MONITOR_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(target_os = "windows")]
pub(super) const ALIVE_EXIT_THRESHOLD: u32 =
    LIVENESS_TIMEOUT_SECS.div_ceil(MONITOR_INTERVAL.as_secs()) as u32;
