//! Periodic liveness monitoring and self-restart PID rediscovery.
//!
//! Snap-then-apply: snapshot Live slots under a short lock, probe OS state
//! without holding any lock, then apply results only if `(instance_id, RunId)`
//! still matches a Live slot. A stale observation can never rewrite a newer run.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::proc;
use crate::sync::lock_mutex_recover;

#[cfg(target_os = "windows")]
use super::ALIVE_EXIT_THRESHOLD;
use super::run::RunId;
use super::state::apply_slot_event;
use super::transition::{LifecycleEvent, SlotKind};
use super::{MONITOR_INTERVAL, Supervisor};

struct LiveSnapshot {
    id: String,
    run_id: RunId,
    port: u16,
    pid: u32,
    child_alive: Option<bool>,
    executable_path: PathBuf,
    allowed_executables: Vec<PathBuf>,
    dashboard_enabled: bool,
    alive_failure_count: u32,
    next_alive_check_at: Option<Instant>,
}

enum MonitorOutcome {
    Dead {
        id: String,
        run_id: RunId,
    },
    Alive {
        id: String,
        run_id: RunId,
        alive_failure_count: u32,
        next_alive_check_at: Option<Instant>,
        new_pid: Option<u32>,
    },
}

impl Supervisor {
    /// Run the periodic monitor loop until `shutdown_rx` becomes true.
    pub async fn run_monitor_loop(
        self: Arc<Self>,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) {
        let mut tick = tokio::time::interval(MONITOR_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    if self.is_shutting_down() {
                        break;
                    }
                    self.poll_instances();
                }
            }
        }
    }

    pub(crate) fn poll_instances(&self) {
        let entries: Vec<LiveSnapshot> = {
            let state = lock_mutex_recover(&self.state, "Supervisor.state");
            if state.shutting_down {
                return;
            }
            state
                .slots
                .iter()
                .filter_map(|(id, entry)| {
                    if entry.kind != SlotKind::Live {
                        return None;
                    }
                    let p = entry.process.as_ref()?;
                    Some(LiveSnapshot {
                        id: id.clone(),
                        run_id: entry.run_id,
                        port: entry.port,
                        pid: p.pid,
                        child_alive: p.child.as_ref().map(|child| !child.exited()),
                        executable_path: p.executable_path.clone(),
                        allowed_executables: p.allowed_executables.clone(),
                        dashboard_enabled: entry.dashboard_enabled,
                        alive_failure_count: p.alive_failure_count,
                        next_alive_check_at: p.next_alive_check_at,
                    })
                })
                .collect()
        };

        if entries.is_empty() {
            return;
        }

        let now = Instant::now();
        let mut outcomes = Vec::with_capacity(entries.len());
        for entry in &entries {
            match evaluate_liveness(entry, now) {
                Some(outcome) => outcomes.push(outcome),
                None => outcomes.push(MonitorOutcome::Dead {
                    id: entry.id.clone(),
                    run_id: entry.run_id,
                }),
            }
        }

        {
            let mut state = lock_mutex_recover(&self.state, "Supervisor.state");
            for outcome in outcomes {
                match outcome {
                    MonitorOutcome::Dead { id, run_id } => {
                        if let Some(entry) = state.slots.get_mut(&id)
                            && entry.run_id == run_id
                            && entry.kind == SlotKind::Live
                        {
                            apply_slot_event(&mut state, &id, LifecycleEvent::ProcessDied);
                            log::info!("Removed dead process tracking entry for instance {id}");
                        }
                    }
                    MonitorOutcome::Alive {
                        id,
                        run_id,
                        alive_failure_count,
                        next_alive_check_at,
                        new_pid,
                    } => {
                        if let Some(entry) = state.slots.get_mut(&id) {
                            if entry.kind != SlotKind::Live || entry.run_id != run_id {
                                log::debug!(
                                    "Dropping stale liveness result for instance {id} (run {} != current run {})",
                                    run_id.get(),
                                    entry.run_id.get()
                                );
                                continue;
                            }
                            if let Some(p) = entry.process.as_mut() {
                                p.alive_failure_count = alive_failure_count;
                                p.next_alive_check_at = next_alive_check_at;
                                if let Some(new_pid) = new_pid {
                                    log::info!(
                                        "Instance {id} PID updated: {} -> {} (port {})",
                                        p.pid,
                                        new_pid,
                                        entry.port
                                    );
                                    p.child = None;
                                    p.pid = new_pid;
                                    if let Some(path) =
                                        proc::resolve_process_executable_path(new_pid)
                                    {
                                        p.executable_path = path;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn evaluate_liveness(entry: &LiveSnapshot, now: Instant) -> Option<MonitorOutcome> {
    if let Some(next_at) = entry.next_alive_check_at
        && now < next_at
    {
        return Some(MonitorOutcome::Alive {
            id: entry.id.clone(),
            run_id: entry.run_id,
            alive_failure_count: entry.alive_failure_count,
            next_alive_check_at: entry.next_alive_check_at,
            new_pid: None,
        });
    }

    let alive = entry
        .child_alive
        .unwrap_or_else(|| proc::is_expected_process_alive(entry.pid, &entry.executable_path));
    let (alive_failure_count, next_alive_check_at, new_pid) = if alive {
        (0, None, None)
    } else {
        probe_liveness(entry, now)?
    };

    if !entry.dashboard_enabled && next_alive_check_at.is_some() {
        return None;
    }

    Some(MonitorOutcome::Alive {
        id: entry.id.clone(),
        run_id: entry.run_id,
        alive_failure_count,
        next_alive_check_at,
        new_pid,
    })
}

#[cfg(target_os = "windows")]
fn probe_liveness(
    entry: &LiveSnapshot,
    now: Instant,
) -> Option<(u32, Option<Instant>, Option<u32>)> {
    // Initial PID gone: AstrBot Core may have self-restarted into a new PID.
    // Rediscover via TCP table filtered by our executable allowlist.
    for new_pid in proc::find_pids_listening_on_port(entry.port, &entry.allowed_executables) {
        if new_pid != entry.pid
            && proc::can_signal_expected_process(new_pid, &entry.allowed_executables)
        {
            log::info!(
                "Instance {} rediscovered on port {} with new PID {} (was {})",
                entry.id,
                entry.port,
                new_pid,
                entry.pid
            );
            return Some((0, None, Some(new_pid)));
        }
    }

    let new_count = entry.alive_failure_count.saturating_add(1);
    if new_count >= ALIVE_EXIT_THRESHOLD {
        log::warn!(
            "Instance {} liveness probe failed {} times, treating process as exited",
            entry.id,
            new_count
        );
        None
    } else {
        Some((new_count, Some(now + MONITOR_INTERVAL), None))
    }
}

#[cfg(not(target_os = "windows"))]
fn probe_liveness(
    entry: &LiveSnapshot,
    _now: Instant,
) -> Option<(u32, Option<Instant>, Option<u32>)> {
    // On Unix, if the initial child forked/exec'd a replacement on the same
    // port, give it a brief chance to be discovered before declaring death.
    if entry.port > 0 {
        for new_pid in proc::find_pids_listening_on_port(entry.port, &entry.allowed_executables) {
            if new_pid != entry.pid
                && proc::can_signal_expected_process(new_pid, &entry.allowed_executables)
            {
                return Some((0, None, Some(new_pid)));
            }
        }
    }

    None
}
