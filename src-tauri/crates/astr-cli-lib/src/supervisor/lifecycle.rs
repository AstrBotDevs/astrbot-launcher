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
        let pid = target.pid;
        let exe = &target.executable_path;
        let allowed = &target.allowed_executables;
        let signal = if force {
            proc::force_kill(pid, exe, allowed).await
        } else {
            self.graceful_then_force(
                id,
                pid,
                exe,
                allowed,
                target.shutdown_timeout_secs,
                target.ctrlc_helper_exe.as_deref(),
            )
            .await
        };
        // A rediscovered process has no Child::wait callback. Confirm its
        // identity directly, including when the signal raced with exit.
        let deadline = Instant::now() + Duration::from_secs(15);
        while proc::is_expected_process_alive(pid, exe) {
            if signal.is_err() || Instant::now() >= deadline {
                let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
                if let Some(entry) = state.slots.get_mut(id) {
                    entry.apply(LifecycleEvent::StopFailed);
                }
                return Err(signal.err().unwrap_or_else(|| {
                    AppError::process(format!("Instance '{id}' did not stop cleanly"))
                }));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
        apply_slot_event(&mut state, id, LifecycleEvent::StopCompleted);
        Ok(self.snapshot_locked(&state, id))
    }

    async fn graceful_then_force(
        &self,
        instance_id: &str,
        pid: u32,
        exe: &Path,
        allowed: &[PathBuf],
        timeout_secs: u64,
        helper_exe: Option<&Path>,
    ) -> Result<()> {
        if !proc::can_signal_expected_process(pid, allowed) {
            return Ok(());
        }

        let options = proc::ShutdownOptions {
            data_root: self.paths.root(),
            helper_exe,
        };
        if let Err(e) = proc::graceful_shutdown(instance_id, pid, exe, allowed, &options).await {
            log::warn!("Graceful shutdown signal to {instance_id} (PID {pid}) failed: {e}");
        }

        let timeout = Duration::from_secs(timeout_secs.max(1));
        let start = Instant::now();
        while start.elapsed() < timeout {
            if !proc::is_expected_process_alive(pid, exe) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        log::warn!(
            "Instance {instance_id} (PID {pid}) did not exit within {timeout:?}; force killing"
        );
        if proc::can_signal_expected_process(pid, allowed) {
            proc::force_kill(pid, exe, allowed).await?;
        }
        Ok(())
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
    port: u16,
    pid: u32,
    executable_path: PathBuf,
    allowed_executables: Vec<PathBuf>,
    shutdown_timeout_secs: u64,
    ctrlc_helper_exe: Option<PathBuf>,
}
