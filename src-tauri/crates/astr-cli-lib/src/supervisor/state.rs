//! Supervisor state slots, status snapshots, persistence, and exit tracking.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::error::{AppError, Result};
use crate::instance::types::{InstanceState, RuntimeInstanceInfo};
use crate::ipc::protocol::SignalTarget;
use crate::paths::Paths;
use crate::proc;
use crate::runtime::desired::update_desired_running;
use crate::sync::lock_mutex_recover;

use super::logs::LogHub;
use super::run::{RunId, RunIdAllocator};
use super::transition::{LifecycleEvent, SlotKind, transition};

pub(super) struct RunningProcess {
    /// Absent after rediscovering a replacement process by port.
    pub(super) child: Option<super::child::DirectChild>,
    pub(super) pid: u32,
    pub(super) executable_path: PathBuf,
    pub(super) allowed_executables: Vec<PathBuf>,
    pub(super) shutdown_timeout_secs: u64,
    pub(super) ctrlc_helper_exe: Option<PathBuf>,
    pub(super) desktop_session_secret: Option<String>,
    /// Keeps the Windows job handle alive while tracked; dropping it lets
    /// `KILL_ON_JOB_CLOSE` clean up any remaining descendant processes.
    pub(super) _job_guard: proc::JobGuard,
    pub(super) alive_failure_count: u32,
    pub(super) next_alive_check_at: Option<Instant>,
}

pub(super) struct SlotEntry {
    pub(super) kind: SlotKind,
    pub(super) run_id: RunId,
    pub(super) dashboard_enabled: bool,
    pub(super) port: u16,
    /// Launch-cancellation channel. Present only while the slot is Starting:
    /// the launch phase is the sole receiver's lifetime, so the sender is
    /// taken once the launch resolves (successfully or not).
    pub(super) stop_tx: Option<watch::Sender<bool>>,
    pub(super) process: Option<RunningProcess>,
}

impl SlotEntry {
    /// Validate and commit under the same supervisor state lock.
    pub(super) fn apply(&mut self, event: LifecycleEvent) -> bool {
        let Some(next) = transition(self.kind, event) else {
            return false;
        };
        self.kind = next;
        true
    }
}

/// Apply a lifecycle event to the named slot. A slot that reaches `Idle` is
/// removed outright: a stopped instance owns no slot, so tombstones can never
/// accumulate stale run ids, ports, or dashboards.
pub(super) fn apply_slot_event(
    state: &mut SupervisorState,
    id: &str,
    event: LifecycleEvent,
) -> bool {
    let Some(entry) = state.slots.get_mut(id) else {
        return false;
    };
    if !entry.apply(event) {
        return false;
    }
    if entry.kind == SlotKind::Idle {
        state.slots.remove(id);
    }
    true
}

#[derive(Default)]
pub(super) struct SupervisorState {
    pub(super) slots: BTreeMap<String, SlotEntry>,
    pub(super) shutting_down: bool,
}

pub struct Supervisor {
    pub paths: Paths,
    pub(super) state: Mutex<SupervisorState>,
    op_locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub(super) run_ids: RunIdAllocator,
    pub logs: LogHub,
}

impl Supervisor {
    pub fn new(paths: Paths) -> Arc<Self> {
        Arc::new(Self {
            paths,
            state: Mutex::new(SupervisorState::default()),
            op_locks: Mutex::new(BTreeMap::new()),
            run_ids: RunIdAllocator::default(),
            logs: LogHub::new(),
        })
    }

    /// Record whether the user wants this instance running. The persisted
    /// `run/desired-state.json` is the only source of truth; every mutation
    /// is a locked read-modify-write, so a daemon crash or restart can never
    /// resurrect a deleted instance from a stale in-memory snapshot.
    pub(super) fn set_desired(&self, instance_id: &str, desired: bool) {
        let result = update_desired_running(&self.paths, |set| {
            if desired {
                set.insert(instance_id.to_string());
            } else {
                set.remove(instance_id);
            }
            Ok(())
        });
        if let Err(err) = result {
            log::warn!("Failed to persist desired running state for {instance_id}: {err}");
        }
    }

    pub(super) fn instance_op_lock(&self, instance_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = lock_mutex_recover(&self.op_locks, "Supervisor.op_locks");
        // Only the map owns unused locks. Never replace a lock with waiters.
        guard.retain(|_, lock| Arc::strong_count(lock) > 1);
        guard
            .entry(instance_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn is_shutting_down(&self) -> bool {
        lock_mutex_recover(&self.state, "Supervisor.state").shutting_down
    }

    pub fn mark_shutting_down(&self) {
        lock_mutex_recover(&self.state, "Supervisor.state").shutting_down = true;
    }

    pub fn active_instance_ids(&self) -> Vec<String> {
        let state = lock_mutex_recover(&self.state, "Supervisor.state");
        state.slots.keys().cloned().collect()
    }

    pub fn status(&self, instance_id: Option<&str>) -> Vec<RuntimeInstanceInfo> {
        let state = lock_mutex_recover(&self.state, "Supervisor.state");
        match instance_id {
            Some(id) => vec![self.snapshot_locked(&state, id)],
            None => state
                .slots
                .keys()
                .map(|id| self.snapshot_locked(&state, id))
                .collect(),
        }
    }

    /// OS signal target for graceful shutdown of a daemon-managed instance.
    ///
    /// This is the daemon-side half of the Windows `__ctrlc` helper contract:
    /// the helper resolves its target by instance ID over local IPC and must
    /// never be handed a PID this daemon is not actively supervising, so the
    /// "does this process belong to this project" decision lives here alone.
    pub fn signal_target(&self, instance_id: &str) -> Result<SignalTarget> {
        crate::config::validate_instance_id(instance_id)?;
        let state = lock_mutex_recover(&self.state, "Supervisor.state");
        let process = state
            .slots
            .get(instance_id)
            .and_then(|entry| entry.process.as_ref());
        let Some(process) = process else {
            return Err(AppError::instance_not_running(instance_id));
        };
        Ok(SignalTarget {
            pid: process.pid,
            executable_path: process.executable_path.clone(),
        })
    }

    pub(super) fn snapshot_locked(
        &self,
        state: &SupervisorState,
        instance_id: &str,
    ) -> RuntimeInstanceInfo {
        let Some(entry) = state.slots.get(instance_id) else {
            return RuntimeInstanceInfo::stopped(instance_id);
        };
        let pid = entry.process.as_ref().map(|p| p.pid);
        let child = entry.process.as_ref().and_then(|p| p.child.as_ref());
        RuntimeInstanceInfo {
            instance_id: instance_id.to_string(),
            state: if child.is_some_and(|child| child.status_unknown()) {
                InstanceState::Unknown
            } else {
                entry.kind.as_state()
            },
            pid,
            run_id: Some(entry.run_id.get()),
            port: entry.port,
            dashboard_enabled: entry.dashboard_enabled,
        }
    }
}

/// Resolve the spawned child's executable path, retrying briefly while the OS
/// process object initializes.
pub(super) async fn resolve_child_executable_path(
    child: &mut tokio::process::Child,
    pid: u32,
) -> crate::error::Result<PathBuf> {
    for _ in 0..10 {
        if let Some(path) = proc::resolve_process_executable_path(pid) {
            return Ok(path);
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let _ = child.kill().await;
    Err(crate::error::AppError::process(format!(
        "Failed to resolve executable path for PID {pid}"
    )))
}

#[cfg(test)]
#[allow(clippy::expect_used)] // Tests panic on failed setup/assertions for clear diagnostics.
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn signal_target_requires_live_managed_process() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        let supervisor = Supervisor::new(paths);

        let err = supervisor
            .signal_target("default")
            .expect_err("unmanaged instance must not yield a signal target");
        assert_eq!(err.kind(), ErrorKind::InstanceNotRunning);

        let err = supervisor
            .signal_target("../escape")
            .expect_err("invalid instance id must be rejected");
        assert_eq!(err.kind(), ErrorKind::Config);
    }
}
