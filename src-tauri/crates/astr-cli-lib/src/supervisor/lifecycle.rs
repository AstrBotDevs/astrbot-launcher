//! Start, stop, restart, and shutdown lifecycle operations.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::error::{AppError, ErrorKind, Result};
use crate::instance::types::RuntimeInstanceInfo;
use crate::locking::FileLock;
use crate::proc;
use crate::progress::{EventSink, ProgressEvent};
use crate::runtime::spec::LaunchSpec;
use crate::sync::lock_mutex_recover;

use super::launch::launch_with_fallback;
use super::state::{SlotEntry, Supervisor, apply_slot_event};
use super::transition::{LifecycleEvent, SlotKind, transition};

impl Supervisor {
    pub async fn start(
        self: &Arc<Self>,
        spec: LaunchSpec,
        wait: bool,
        events: &dyn EventSink,
    ) -> Result<RuntimeInstanceInfo> {
        let instance_id = spec.instance_id.clone();
        let op_lock = self.instance_op_lock(&instance_id);
        let _op_guard = op_lock.lock().await;
        let info = self.start_locked(spec, wait, events).await?;
        self.set_desired(&instance_id, true);
        Ok(info)
    }

    /// A deferred restore must not override a concurrent stop. Check intent
    /// under the same operation lock as start/stop and never write it back.
    pub(crate) async fn restore_if_desired(self: &Arc<Self>, spec: LaunchSpec) -> Result<()> {
        let op_lock = self.instance_op_lock(&spec.instance_id);
        let _guard = op_lock.lock().await;
        if !crate::runtime::desired::load_desired_running(&self.paths).contains(&spec.instance_id) {
            return Ok(());
        }
        let info = self
            .start_locked(spec, false, &crate::progress::NullSink)
            .await?;
        log::info!("Restored instance {}", info.instance_id);
        Ok(())
    }

    async fn start_locked(
        self: &Arc<Self>,
        spec: LaunchSpec,
        wait: bool,
        events: &dyn EventSink,
    ) -> Result<RuntimeInstanceInfo> {
        let instance_id = spec.instance_id.clone();
        crate::config::validate_instance_id(&instance_id)?;

        let mut stop_rx = {
            let state = lock_mutex_recover(&self.state, "Supervisor.state");
            if state.shutting_down {
                return Err(AppError::process(
                    "Daemon is shutting down; cannot start instance",
                ));
            }
            let current = state
                .slots
                .get(&instance_id)
                .map(|e| e.kind)
                .unwrap_or(SlotKind::Idle);
            if transition(current, LifecycleEvent::StartRequested).is_none() {
                return Err(AppError::instance_running(&instance_id));
            }
            drop(state);

            // Publish Starting under the same instance lock as destructive operations.
            // After releasing it, those operations must recheck the daemon slot.
            let _launch_lock = FileLock::try_acquire_instance(&self.paths, &instance_id)?;
            let manifest = crate::config::AppManifest::load(&self.paths).map_err(|e| {
                AppError::other(format!("Failed to re-read manifest before launch: {e}"))
            })?;
            let current_config = manifest
                .instances
                .get(&instance_id)
                .ok_or_else(|| AppError::instance_not_found(&instance_id))?;
            crate::runtime::preflight::validate_launch_config(&spec, current_config)?;

            let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
            if state.shutting_down {
                return Err(AppError::process(
                    "Daemon is shutting down; cannot start instance",
                ));
            }
            let current = state
                .slots
                .get(&instance_id)
                .map(|e| e.kind)
                .unwrap_or(SlotKind::Idle);
            let kind = transition(current, LifecycleEvent::StartRequested)
                .ok_or_else(|| AppError::instance_running(&instance_id))?;
            let run_id = self.run_ids.allocate();
            let (stop_tx, stop_rx) = watch::channel(false);
            state.slots.insert(
                instance_id.clone(),
                SlotEntry {
                    kind,
                    run_id,
                    dashboard_enabled: spec.dashboard_enabled,
                    port: spec.port,
                    stop_tx: Some(stop_tx),
                    process: None,
                },
            );
            stop_rx
        };

        let launch_result = launch_with_fallback(self, &spec, wait, &mut stop_rx, events).await;

        match launch_result {
            Ok(process) => {
                let info = {
                    let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
                    let entry = state
                        .slots
                        .get_mut(&instance_id)
                        .ok_or_else(|| AppError::instance_not_running(&instance_id))?;
                    // The per-instance operation lock covers the entire launch.
                    entry.apply(LifecycleEvent::LaunchSucceeded);
                    // The launch is over: its stop receiver is gone, so the
                    // cancellation sender has no further meaning.
                    entry.stop_tx = None;
                    entry.process = Some(process);
                    self.snapshot_locked(&state, &instance_id)
                };

                events.emit(ProgressEvent {
                    kind: "deploy".to_string(),
                    id: instance_id,
                    step: "done".to_string(),
                    message: "Instance started".to_string(),
                    progress: None,
                    downloaded: None,
                    total: None,
                });
                Ok(info)
            }
            Err(err) => {
                let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
                apply_slot_event(&mut state, &instance_id, LifecycleEvent::LaunchFailed);
                Err(err)
            }
        }
    }

    pub async fn stop(
        self: &Arc<Self>,
        instance_id: &str,
        force: bool,
        wait: bool,
    ) -> Result<RuntimeInstanceInfo> {
        // Fast-path cancellation: a slow startup holds the instance op lock
        // while waiting for readiness. Signal its stop channel *before*
        // queueing behind that lock so `stop` never waits out the full
        // startup timeout just to cancel a launch in progress. The signal is
        // only sent for Starting slots — a Live process must keep marking its
        // eventual exit as unexpected until a real stop request lands, and
        // the stop channel only exists during the launch phase.
        let fast_stop_tx = {
            let state = lock_mutex_recover(&self.state, "Supervisor.state");
            state
                .slots
                .get(instance_id)
                .filter(|entry| entry.kind == SlotKind::Starting)
                .and_then(|entry| entry.stop_tx.clone())
        };
        if let Some(tx) = fast_stop_tx {
            let _ = tx.send(true);
        }

        let op_lock = self.instance_op_lock(instance_id);
        let guard = op_lock.lock_owned().await;
        // Update desired-running only after the op lock is held. A start
        // queued ahead of us then finishes (and sets desired=true) before we
        // clear the flag here, so a stop can never be resurrected by an
        // earlier in-flight start.
        if !self.is_shutting_down() {
            self.set_desired(instance_id, false);
        }
        let Some(target) = self.begin_stop(instance_id)? else {
            FileLock::ensure_core_stopped(&self.paths, instance_id)?;
            return Ok(self.stop_snapshot(instance_id));
        };
        if wait {
            return self.finish_stop(instance_id, target, force).await;
        }
        let snapshot = self.stop_snapshot(instance_id);
        let sup = Arc::clone(self);
        let id = instance_id.to_owned();
        tokio::spawn(async move {
            // A queued restart must wait for the same completion as a blocking stop.
            let _guard = guard;
            if let Err(err) = sup.finish_stop(&id, target, force).await {
                log::warn!("Background stop of {id} failed: {err}");
            }
        });
        Ok(snapshot)
    }

    fn stop_snapshot(&self, id: &str) -> RuntimeInstanceInfo {
        let state = lock_mutex_recover(&self.state, "Supervisor.state");
        self.snapshot_locked(&state, id)
    }

    fn begin_stop(&self, id: &str) -> Result<Option<StopTarget>> {
        let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
        let Some(entry) = state.slots.get_mut(id) else {
            return Ok(None);
        };
        let p = entry
            .process
            .as_ref()
            .ok_or_else(|| AppError::instance_not_running(id))?;
        let target = StopTarget {
            child: p.child.clone(),
            dashboard_enabled: entry.dashboard_enabled,
            port: entry.port,
            pid: p.pid,
            executable_path: p.executable_path.clone(),
            allowed_executables: p.allowed_executables.clone(),
            shutdown_timeout_secs: p.shutdown_timeout_secs,
            ctrlc_helper_exe: p.ctrlc_helper_exe.clone(),
        };
        if !entry.apply(LifecycleEvent::StopRequested) {
            return Err(AppError::instance_busy(
                id,
                format!("Instance '{id}' is busy"),
            ));
        }
        Ok(Some(target))
    }

    async fn finish_stop(
        &self,
        id: &str,
        target: StopTarget,
        force: bool,
    ) -> Result<RuntimeInstanceInfo> {
        let result = target.stop(id, self.paths.root(), force).await;
        let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
        if let Err(e) = result {
            apply_slot_event(&mut state, id, LifecycleEvent::StopFailed);
            return Err(e);
        }
        apply_slot_event(&mut state, id, LifecycleEvent::StopCompleted);
        Ok(self.snapshot_locked(&state, id))
    }

    pub async fn restart(
        self: &Arc<Self>,
        mut spec: LaunchSpec,
        wait: bool,
        events: &dyn EventSink,
    ) -> Result<RuntimeInstanceInfo> {
        let instance_id = spec.instance_id.clone();
        let op_lock = self.instance_op_lock(&instance_id);
        let _op_guard = op_lock.lock().await;
        // Restart must fully wait out the stop: the runtime port check below
        // assumes the old process (and its listener) is gone.
        let mut reuse_port = false;
        if let Some(target) = self.begin_stop(&instance_id)? {
            reuse_port = spec.port != 0 && spec.port == target.port;
            self.finish_stop(&instance_id, target, false).await?;
        }
        // On Windows the job's descendants may release the listener shortly
        // after the tracked process exits. Never bypass the bind check.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match crate::runtime::preflight::finalize_runtime_port(&mut spec).await {
                Err(e)
                    if reuse_port
                        && e.kind() == ErrorKind::PortOccupied
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                result => break result?,
            }
        }
        let info = self.start_locked(spec, wait, events).await?;
        self.set_desired(&instance_id, true);
        Ok(info)
    }

    pub async fn stop_all(self: &Arc<Self>) {
        let ids = self.active_instance_ids();
        for id in ids {
            if let Err(e) = self.stop(&id, false, true).await {
                log::warn!("Failed to stop instance {id} during daemon shutdown: {e}");
                let _ = self.stop(&id, true, true).await;
            }
        }
    }
}

/// Signal parameters copied before releasing the state mutex.
struct StopTarget {
    child: Option<super::child::DirectChild>,
    dashboard_enabled: bool,
    port: u16,
    pid: u32,
    executable_path: PathBuf,
    allowed_executables: Vec<PathBuf>,
    shutdown_timeout_secs: u64,
    ctrlc_helper_exe: Option<PathBuf>,
}

impl StopTarget {
    async fn stop(self, id: &str, data_root: &Path, force: bool) -> Result<()> {
        self.stop_process(id, data_root, force).await?;
        // A self-restart can hand off the port before the next monitor tick.
        // Keep the slot live for rediscovery instead of reporting Stopped or
        // signalling another process based on its port alone.
        if self.dashboard_enabled && self.port != 0 {
            let replacement = tokio::task::spawn_blocking(move || {
                super::monitor::replacement_pid(self.port, self.pid, &self.allowed_executables)
            })
            .await
            .map_err(|e| AppError::process(format!("Cannot check Core listener: {e}")))?;
            if let Some(pid) = replacement {
                return Err(AppError::process(format!(
                    "Instance '{id}' restarted with PID {pid} during stop. Retry after rediscovery."
                )));
            }
        }
        Ok(())
    }

    async fn stop_process(&self, id: &str, data_root: &Path, force: bool) -> Result<()> {
        if self.child.as_ref().is_some_and(|child| child.exited()) {
            return Ok(());
        }
        if !force {
            if let Err(e) = self.interrupt(id, data_root).await {
                log::warn!("Graceful shutdown signal to {id} failed: {e}");
            }
            let grace = Duration::from_secs(self.shutdown_timeout_secs.max(1));
            if self.wait_for_exit(grace).await? {
                return Ok(());
            }
            log::warn!("Instance {id} did not exit within {grace:?}; force killing");
        }

        let timeout = Duration::from_secs(15);
        if let Some(child) = &self.child {
            return child.kill_and_wait(timeout).await;
        }
        // Rediscovered processes have no Child handle. Retain identity
        // checks both when signalling them and when polling for exit.
        let signal =
            proc::force_kill(self.pid, &self.executable_path, &self.allowed_executables).await;
        if !proc::is_expected_process_alive(self.pid, &self.executable_path) {
            return Ok(());
        }
        signal?;
        if !self.wait_for_exit(timeout).await? {
            return Err(AppError::process(format!(
                "Instance '{id}' did not stop cleanly"
            )));
        }
        Ok(())
    }

    async fn interrupt(&self, id: &str, data_root: &Path) -> Result<()> {
        #[cfg(unix)]
        if let Some(child) = &self.child {
            child.interrupt();
            return Ok(());
        }
        let options = proc::ShutdownOptions {
            data_root,
            helper_exe: self.ctrlc_helper_exe.as_deref(),
        };
        proc::graceful_shutdown(
            id,
            self.pid,
            &self.executable_path,
            &self.allowed_executables,
            &options,
        )
        .await
    }

    async fn wait_for_exit(&self, timeout: Duration) -> Result<bool> {
        if let Some(child) = &self.child {
            return match tokio::time::timeout(timeout, child.wait()).await {
                Ok(result) => result.map(|()| true),
                Err(_) => Ok(false),
            };
        }
        let deadline = Instant::now() + timeout;
        while proc::is_expected_process_alive(self.pid, &self.executable_path) {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(true)
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::supervisor::child::DirectChild;

    #[tokio::test]
    async fn exited_child_with_a_verified_replacement_cannot_report_stopped() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let exe =
            proc::resolve_process_executable_path(std::process::id()).expect("test executable");
        let child = tokio::process::Command::new("/usr/bin/true")
            .spawn()
            .expect("spawn");
        let pid = child.id().expect("pid");
        let child = DirectChild::track(child);
        child.wait().await.expect("direct child exit");
        let target = StopTarget {
            child: Some(child),
            dashboard_enabled: true,
            port: listener.local_addr().expect("address").port(),
            pid,
            executable_path: PathBuf::from("/usr/bin/true"),
            allowed_executables: vec![exe],
            shutdown_timeout_secs: 1,
            ctrlc_helper_exe: None,
        };
        let error = target
            .stop("bot", Path::new("."), false)
            .await
            .expect_err("replacement");
        assert!(error.to_string().contains(&std::process::id().to_string()));
    }
}
