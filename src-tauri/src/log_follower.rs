//! Live log streaming for the desktop shell.
//!
//! Instances are started and stopped by the daemon and by CLI invocations
//! that never pass through Tauri commands, so the shell keeps one tiny
//! background discovery loop: every [`DISCOVERY_INTERVAL`] it asks the daemon
//! for its instance slots — a single cheap, local IPC status call with no
//! file scans and no resource aggregation — and reconciles per-instance log
//! stream tasks. Each stream follows the daemon's log feed with replay
//! dedup, forwards lines to the frontend log bus, and detects first-run
//! default credentials.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use astr_cli_lib::instance::types::InstanceState;
use astr_cli_lib::ipc::DaemonClient;
use astr_cli_lib::ipc::protocol::LogLine;
use astr_cli_lib::paths::Paths;
use astr_cli_lib::supervisor::credentials::DefaultCredentialsDetector;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter as _, Manager as _};
use tokio::sync::watch;

use crate::events::{
    DEFAULT_CREDENTIALS_EVENT, DefaultCredentialsPayload, LOG_ENTRY_EVENT, LogEntryPayload,
};

const DISCOVERY_INTERVAL: Duration = Duration::from_secs(2);
const LOG_REPLAY_LINES: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
struct LogRun {
    daemon_pid: Option<u32>,
    run_id: Option<u64>,
}

type LogTasks = BTreeMap<String, (LogRun, tokio::task::JoinHandle<()>)>;

pub fn spawn_log_follower(
    app_handle: AppHandle,
    paths: Paths,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    // Spawned from the synchronous Tauri `setup` hook where no Tokio reactor
    // is entered yet, so this must go through Tauri's own async runtime entry.
    tauri::async_runtime::spawn(async move {
        let mut log_tasks: LogTasks = BTreeMap::new();
        let mut ticker = tokio::time::interval(DISCOVERY_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    poll_once(&app_handle, &paths, &mut log_tasks).await;
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }

        for (_, (_, task)) in log_tasks {
            task.abort();
        }
    })
}

async fn poll_once(app_handle: &AppHandle, paths: &Paths, log_tasks: &mut LogTasks) {
    // One authenticated connection yields both the daemon identity (pid for
    // the run-generation key) and the live slots. This is the only backend
    // polling left in the shell: a local socket round-trip, deliberately free
    // of backup scans, component probes, or full status aggregation.
    let Some((daemon_pid, slots)) = astr_cli_lib::ops::collect_daemon_slots(paths).await else {
        // A failed RPC does not prove the runs ended. Preserve the replay
        // window until the next authoritative snapshot confirms the
        // generation.
        return;
    };
    let active: BTreeMap<String, LogRun> = slots
        .iter()
        .filter(|s| matches!(s.state, InstanceState::Running | InstanceState::Starting))
        .map(|s| {
            (
                s.instance_id.clone(),
                LogRun {
                    daemon_pid,
                    run_id: s.run_id,
                },
            )
        })
        .collect();
    sync_log_tasks(app_handle, &active, log_tasks);
}

fn sync_log_tasks(app_handle: &AppHandle, runs: &BTreeMap<String, LogRun>, tasks: &mut LogTasks) {
    tasks.retain(|id, (run, task)| {
        if runs.get(id) != Some(run) || task.is_finished() {
            task.abort();
            return false;
        }
        true
    });
    for (id, &run) in runs {
        tasks.entry(id.clone()).or_insert_with(|| {
            (
                run,
                tokio::spawn(follow_instance_logs(app_handle.clone(), id.clone())),
            )
        });
    }
}

type LineKey = (String, String, String);

#[derive(Default)]
struct ReplayWindow {
    recent: VecDeque<LineKey>,
    pending: VecDeque<LineKey>,
}

impl ReplayWindow {
    fn reconnect(&mut self) {
        self.pending.clone_from(&self.recent);
    }

    fn accept(&mut self, line: &LogLine) -> bool {
        let key = (
            line.timestamp.clone(),
            line.stream.clone(),
            line.message.clone(),
        );
        if line.replay
            && let Some(index) = self.pending.iter().position(|old| old == &key)
        {
            self.pending.remove(index);
            return false;
        }
        if self.recent.len() == LOG_REPLAY_LINES {
            self.recent.pop_front();
        }
        self.recent.push_back(key);
        true
    }
}

async fn follow_instance_logs(app_handle: AppHandle, instance_id: String) {
    let (paths, display_name) = {
        let state = app_handle.state::<crate::commands::AppState>();
        let ctx = state.ctx.read().await;
        let name = ctx
            .manifest()
            .ok()
            .and_then(|m| m.instances.get(&instance_id).map(|i| i.name.clone()))
            .unwrap_or_else(|| instance_id.clone());
        (ctx.paths.clone(), name)
    };

    let mut window = ReplayWindow::default();
    let mut credentials = DefaultCredentialsDetector::default();
    loop {
        match DaemonClient::connect_existing(&paths).await {
            Ok(Some(mut client)) => {
                window.reconnect();
                let mut on_line = |line: LogLine| {
                    if !window.accept(&line) {
                        return;
                    }
                    handle_log_line(
                        &app_handle,
                        &instance_id,
                        &display_name,
                        &mut credentials,
                        line,
                    );
                };
                if let Err(err) = client
                    .stream_logs(&instance_id, Some(LOG_REPLAY_LINES), true, &mut on_line)
                    .await
                {
                    log::debug!("Log stream ended for {instance_id}: {err}");
                }
            }
            Ok(None) => {}
            Err(err) => log::debug!("Log stream connect failed for {instance_id}: {err}"),
        }
        tokio::time::sleep(DISCOVERY_INTERVAL).await;
    }
}

/// Remembers which initial-credentials line was already announced per
/// instance. The line timestamp acts as a run-generation marker: replayed
/// history never re-triggers the notification, while a GUI that attaches
/// *after* the instance printed its credentials still learns them once.
/// Username + timestamp only — never the password — and in-memory only.
#[derive(Debug, Clone)]
struct CredentialNotice {
    username: String,
    timestamp: String,
}

fn credential_notices() -> &'static Mutex<BTreeMap<String, CredentialNotice>> {
    static NOTICES: OnceLock<Mutex<BTreeMap<String, CredentialNotice>>> = OnceLock::new();
    NOTICES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn handle_log_line(
    app_handle: &AppHandle,
    instance_id: &str,
    display_name: &str,
    credentials: &mut DefaultCredentialsDetector,
    line: LogLine,
) {
    let stdout = line.stream == "stdout";
    let payload = LogEntryPayload::from_instance(instance_id, line);
    let _ = app_handle.emit_to("main", LOG_ENTRY_EVENT, &payload);

    if !stdout {
        return;
    }
    let Some(found) = credentials.push_line(&payload.message) else {
        return;
    };
    let already_announced = credential_notices()
        .lock()
        .ok()
        .and_then(|notices| notices.get(instance_id).cloned())
        .is_some_and(|notice| {
            notice.username == found.username && notice.timestamp == payload.timestamp
        });
    if already_announced {
        return;
    }
    if let Ok(mut notices) = credential_notices().lock() {
        notices.insert(
            instance_id.to_string(),
            CredentialNotice {
                username: found.username.clone(),
                timestamp: payload.timestamp,
            },
        );
    }
    let creds = DefaultCredentialsPayload {
        source: instance_id.to_string(),
        display_name: display_name.to_string(),
        username: found.username,
        password: found.password,
    };
    let _ = app_handle.emit_to("main", DEFAULT_CREDENTIALS_EVENT, creds);
}

/// Shared shutdown signal for background shell tasks.
pub struct ShellTasks {
    shutdown_tx: watch::Sender<bool>,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl ShellTasks {
    pub fn new() -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            shutdown_tx,
            handles: Mutex::new(Vec::new()),
        }
    }

    pub fn spawn_log_follower(&self, app_handle: AppHandle, paths: Paths) {
        let handle = spawn_log_follower(app_handle, paths, self.shutdown_tx.subscribe());
        if let Ok(mut guard) = self.handles.lock() {
            guard.push(handle);
        }
    }

    pub fn stop_all(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Ok(mut guard) = self.handles.lock() {
            for handle in guard.drain(..) {
                handle.abort();
            }
        }
    }
}

impl Default for ShellTasks {
    fn default() -> Self {
        Self::new()
    }
}

/// Register shell-managed background tasks inside Tauri's state container.
pub fn manage_shell_tasks(app: &tauri::App) -> crate::error::Result<()> {
    // The data dir is fixed for the process lifetime (`set_data_dir` only
    // takes effect after a relaunch), so resolve paths once — no lock, no
    // async context needed.
    let data_dir = app
        .state::<crate::commands::AppState>()
        .data_dir()
        .to_path_buf();
    let paths = astr_cli_lib::paths::Paths::new(data_dir)?;
    let tasks = ShellTasks::new();
    tasks.spawn_log_follower(app.handle().clone(), paths);
    app.manage(tasks);
    Ok(())
}

pub fn shutdown_shell_tasks(app_handle: &AppHandle) {
    let tasks = app_handle.state::<ShellTasks>();
    tasks.stop_all();
}

#[cfg(test)]
mod tests {
    use super::{LogLine, ReplayWindow};

    #[test]
    fn reconnect_skips_only_previously_delivered_occurrences() {
        let mut window = ReplayWindow::default();
        let mut line = LogLine {
            timestamp: "2026-01-01T00:00:00Z".into(),
            stream: "stdout".into(),
            message: "retry".into(),
            replay: false,
        };
        assert!(window.accept(&line));
        window.reconnect();
        line.replay = true;
        assert!(!window.accept(&line));
        assert!(window.accept(&line));
        line.message = "written while disconnected".into();
        assert!(window.accept(&line));
        window.reconnect();
        line.replay = false;
        assert!(window.accept(&line));
    }
}
