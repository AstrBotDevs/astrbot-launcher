//! Shared instance and runtime data types (GUI-free).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    Stopped,
    Starting,
    Running,
    Stopping,
    /// The daemon is the designated runtime but could not be queried (hung,
    /// defunct socket, protocol mismatch), so the true state is unknown.
    /// Never produced by the supervisor itself — only by merged client-side
    /// status. Callers must treat this as "possibly running": destructive
    /// flows (delete/restore/clear) must refuse to proceed.
    Unknown,
}

/// Runtime snapshot owned by the daemon supervisor for one instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeInstanceInfo {
    pub instance_id: String,
    pub state: InstanceState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    pub port: u16,
    pub dashboard_enabled: bool,
}

impl RuntimeInstanceInfo {
    pub fn stopped(instance_id: &str) -> Self {
        Self {
            instance_id: instance_id.to_string(),
            state: InstanceState::Stopped,
            pid: None,
            run_id: None,
            port: 0,
            dashboard_enabled: false,
        }
    }
}

/// Merged view of manifest config + daemon runtime state, returned by `astr instance list`.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceStatus {
    pub id: String,
    pub name: String,
    pub state: InstanceState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub port: u16,
    pub version: String,
    pub dashboard_enabled: bool,
    pub configured_host: String,
    pub configured_port: u16,
    pub check_update_enabled: bool,
    /// An auto-backup left by an interrupted version-change pipeline is still
    /// awaiting resolution (restore it or delete it). This is the single fact
    /// behind the "interrupted upgrade" hint; the upgrade pipeline refuses to
    /// run again while it is set. Derived from the backups directory at query
    /// time — nothing extra is persisted for it.
    pub pending_auto_backup: bool,
    /// Whether the instance's exclusive resource is currently held by some
    /// operation — this GUI, the CLI, a foreground `astr run`, or the daemon's
    /// restore pass. Derived from the per-instance file lock at query time;
    /// never persisted, carries no operation type or holder identity, and is
    /// independent of [`InstanceState`] (`busy` says the resource is held,
    /// not that a process is running).
    pub busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairPreserveScope {
    DataDirectory,
    ConfigAndDataFiles,
    CoreConfigAndDataFiles,
    DatabaseOnly,
}

/// Dashboard config from `cmd_config.json`.
#[derive(Debug, Deserialize)]
pub(crate) struct CmdConfigDashboard {
    pub enable: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CmdConfig {
    #[serde(default)]
    pub dashboard: Option<CmdConfigDashboard>,
}
