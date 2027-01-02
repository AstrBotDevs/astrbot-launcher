//! Versioned newline-delimited JSON protocol between CLI and daemon.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::daemon::transition::DaemonTransition;
use crate::error::AppError;
use crate::instance::types::RuntimeInstanceInfo;
use crate::instance::webui_session::WebuiSessionInfo;
use crate::progress::ProgressEvent;
use crate::runtime::spec::LaunchSpec;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientEnvelope {
    pub version: u32,
    pub id: u64,
    pub token: String,
    pub request: ClientRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    Ping,
    Start {
        spec: LaunchSpec,
        wait: bool,
    },
    Stop {
        instance_id: String,
        force: bool,
        wait: bool,
    },
    Restart {
        spec: LaunchSpec,
        wait: bool,
    },
    Status {
        instance_id: Option<String>,
    },
    /// Resolve the OS process that currently backs a daemon-managed instance.
    /// Used by the hidden Windows `__ctrlc` helper so "is this process ours"
    /// stays decided exclusively by the daemon.
    SignalTarget {
        instance_id: String,
    },
    WebuiSession {
        instance_id: String,
    },
    Logs {
        instance_id: String,
        tail: Option<usize>,
        follow: bool,
    },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerEnvelope {
    pub id: u64,
    pub message: ServerMessage,
}

impl ServerEnvelope {
    pub fn new(id: u64, message: ServerMessage) -> Self {
        Self { id, message }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Hello { protocol_version: u32 },
    Pong { daemon_version: String, pid: u32 },
    Status { info: RuntimeInstanceInfo },
    StatusList { instances: Vec<RuntimeInstanceInfo> },
    SignalTarget(SignalTarget),
    WebuiSession(WebuiSessionInfo),
    Progress(ProgressEvent),
    LogSnapshot { lines: Vec<LogLine> },
    Log(LogLine),
    ShuttingDown,
    Error(AppError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    pub timestamp: String,
    pub stream: String,
    pub message: String,
    #[serde(default)]
    pub replay: bool,
}

/// OS signal target of a daemon-managed instance, handed to the Windows
/// `__ctrlc` helper over local IPC. The daemon exclusively decides which
/// processes belong to this project's management; the helper only re-checks
/// that the pinned PID still matches the reported executable (PID-reuse
/// hygiene, not management validation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalTarget {
    pub pid: u32,
    pub executable_path: PathBuf,
}

impl LogLine {
    pub fn format_human(&self) -> String {
        format!("{} [{}] {}", self.timestamp, self.stream, self.message)
    }
}

/// Health classification of the background daemon, assessed client-side.
///
/// This is deliberately a *separate global resource* from per-instance status:
/// one daemon serves every instance, so its health must not be duplicated onto
/// each `InstanceStatus` row (and connection failures must never be flattened
/// into "not running").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonHealth {
    /// No daemon socket/process: a legal, expected state. Managed instances
    /// are genuinely stopped and foreground detection still works.
    Offline,
    /// The daemon answered the authenticated Ping within the timeout.
    Healthy,
    /// A daemon appears to exist (socket present, or a process holds the
    /// daemon lock) but it cannot serve requests — hung, defunct socket,
    /// token mismatch, or protocol version mismatch.
    Unhealthy,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DaemonInfo {
    /// Tri-state health of the daemon; `offline` is not an error.
    pub health: DaemonHealth,
    /// Why the daemon is unhealthy. Absent for `offline` (legal state, no
    /// explanation needed) and for `healthy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_reason: Option<String>,
    /// In-flight stop/restart of the daemon, reported while the daemon cannot
    /// be reached. Absent the moment the daemon answers again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transition: Option<DaemonTransition>,
    pub pid: Option<u32>,
    pub daemon_version: Option<String>,
    pub socket_name: String,
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::instance::types::InstanceState;
    use std::path::PathBuf;

    fn sample_spec() -> LaunchSpec {
        LaunchSpec {
            instance_id: "default".to_string(),
            configured_port: 6185,
            instance_version: "1".into(),
            instance_name: "Default".to_string(),
            program: PathBuf::from("python.exe"),
            args: vec!["main.py".into()],
            cwd: PathBuf::from("core"),
            env: Vec::new(),
            env_remove: Vec::new(),
            clear_proxy_env: false,
            allowed_executables: Vec::new(),
            host: "127.0.0.1".to_string(),
            port: 6185,
            dashboard_enabled: true,
            log_dir: PathBuf::from("logs"),
            log_max_bytes: 1024,
            log_keep_files: 3,
            startup_timeout_secs: 30,
            shutdown_timeout_secs: 5,
            startup_markers: vec!["AstrBot started.".to_string()],
            desktop_session_secret: None,
            desktop_validation_failure_markers: Vec::new(),
            ctrlc_helper_exe: None,
        }
    }

    #[test]
    fn ipc_requests_and_responses_preserve_payloads() {
        let info = RuntimeInstanceInfo {
            instance_id: "default".to_string(),
            state: InstanceState::Running,
            pid: Some(1234),
            run_id: Some(1),
            port: 6185,
            dashboard_enabled: true,
        };
        let spec = sample_spec();
        let messages = vec![
            ServerMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
            ServerMessage::Pong {
                daemon_version: "0.1.0".to_string(),
                pid: 42,
            },
            ServerMessage::Status { info: info.clone() },
            ServerMessage::StatusList {
                instances: vec![info],
            },
            ServerMessage::StatusList { instances: vec![] },
            ServerMessage::SignalTarget(SignalTarget {
                pid: 4321,
                executable_path: PathBuf::from(
                    r"C:\data\instances\default\venv\Scripts\python.exe",
                ),
            }),
            ServerMessage::WebuiSession(WebuiSessionInfo {
                port: 6185,
                desktop_managed: true,
                run_id: Some(1),
                token: Some("jwt".to_string()),
                username: Some("astrbot".to_string()),
            }),
            ServerMessage::Progress(ProgressEvent {
                kind: "deploy".to_string(),
                id: "default".to_string(),
                step: "start".to_string(),
                message: "Starting".to_string(),
                progress: None,
                downloaded: None,
                total: None,
            }),
            ServerMessage::LogSnapshot {
                lines: vec![LogLine {
                    timestamp: "2026-12-12T00:00:00Z".to_string(),
                    stream: "stdout".to_string(),
                    message: "ready".to_string(),
                    replay: true,
                }],
            },
            ServerMessage::Log(LogLine {
                timestamp: "2026-12-12T00:00:01Z".to_string(),
                stream: "stderr".to_string(),
                message: "warn".to_string(),
                replay: false,
            }),
            ServerMessage::ShuttingDown,
            ServerMessage::Error(AppError::new(ErrorKind::InstanceRunning, "already running")),
        ];
        for msg in messages {
            let env = ServerEnvelope::new(1, msg);
            let line = serde_json::to_string(&env).expect("serialize server envelope");
            let back: ServerEnvelope =
                serde_json::from_str(&line).expect("deserialize server envelope");
            assert_eq!(serde_json::to_string(&back).expect("server payload"), line);
        }

        let requests = vec![
            ClientRequest::Ping,
            ClientRequest::Start { spec, wait: true },
            ClientRequest::Stop {
                instance_id: "default".to_string(),
                force: false,
                wait: true,
            },
            ClientRequest::Restart {
                spec: sample_spec(),
                wait: false,
            },
            ClientRequest::Status {
                instance_id: Some("default".to_string()),
            },
            ClientRequest::SignalTarget {
                instance_id: "default".to_string(),
            },
            ClientRequest::WebuiSession {
                instance_id: "default".to_string(),
            },
            ClientRequest::Logs {
                instance_id: "default".to_string(),
                tail: Some(50),
                follow: true,
            },
            ClientRequest::Shutdown,
        ];
        for req in requests {
            let env = ClientEnvelope {
                version: PROTOCOL_VERSION,
                id: 2,
                token: "a".repeat(64),
                request: req,
            };
            let line = serde_json::to_string(&env).expect("serialize client envelope");
            let back: ClientEnvelope =
                serde_json::from_str(&line).expect("deserialize client envelope");
            assert_eq!(serde_json::to_string(&back).expect("client payload"), line);
        }
    }
}
