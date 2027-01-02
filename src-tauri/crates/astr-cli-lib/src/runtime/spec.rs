//! Pure launch specification shared between the CLI and the daemon supervisor.
//!
//! The CLI prepares a [`LaunchSpec`] (program, args, cwd, env, executable
//! allowlist, ports, log policy, readiness markers). The daemon supervises
//! processes purely from this struct and never inspects Python/uv/venv or
//! AstrBot business configuration.

use std::ffi::OsString;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_STARTUP_MARKERS: &[&str] = &["AstrBot started.", "AstrBot 启动完成"];

pub const DEFAULT_DESKTOP_VALIDATION_FAILURE_MARKERS: &[&str] = &[
    "Prepared dashboard files are not compatible with the running core",
    "Dashboard file validation failed, so WebUI features will be unavailable",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchSpec {
    pub instance_id: String,
    /// Manifest port before ephemeral allocation (0 = ephemeral).
    pub configured_port: u16,
    /// Manifest version at spec build time ("" for a freshly ensured built-in).
    pub instance_version: String,
    /// Display name used when surfacing detected initial credentials.
    pub instance_name: String,
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub env_remove: Vec<OsString>,
    /// Strip inherited HTTP_PROXY/HTTPS_PROXY/ALL_PROXY/NO_PROXY before applying `env`.
    pub clear_proxy_env: bool,
    /// Executables this instance is allowed to run as (venv python + base python).
    /// Used to guard against PID reuse and to rediscover Core after self-restart.
    pub allowed_executables: Vec<PathBuf>,
    pub host: String,
    pub port: u16,
    pub dashboard_enabled: bool,
    pub log_dir: PathBuf,
    pub log_max_bytes: u64,
    pub log_keep_files: usize,
    pub startup_timeout_secs: u64,
    pub shutdown_timeout_secs: u64,
    pub startup_markers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_session_secret: Option<String>,
    pub desktop_validation_failure_markers: Vec<String>,
    /// Path to the `astr` binary used for Windows `__ctrlc` graceful stops.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctrlc_helper_exe: Option<PathBuf>,
}

impl LaunchSpec {
    /// Both foreground and daemon launches use the same environment. A daemon
    /// fallback passes None, overriding even legacy specs with desktop variables.
    pub(crate) fn command(&self, desktop_secret: Option<&str>) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args).current_dir(&self.cwd);
        for key in &self.env_remove {
            cmd.env_remove(key);
        }
        if self.clear_proxy_env {
            crate::network::proxy::apply_proxy_env_std(&mut cmd, &[]);
        }
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
        if let Some(secret) = desktop_secret {
            cmd.env("ASTRBOT_DESKTOP_MANAGED", "1")
                .env("ASTRBOT_DESKTOP_SESSION_SECRET", secret);
        } else {
            cmd.env_remove("ASTRBOT_DESKTOP_MANAGED")
                .env_remove("ASTRBOT_DESKTOP_SESSION_SECRET");
        }
        cmd
    }
}

pub(crate) fn matches_marker(line: &str, markers: &[String]) -> bool {
    markers.iter().any(|marker| line.contains(marker))
}
