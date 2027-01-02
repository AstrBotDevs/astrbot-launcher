//! Daemon server: single-instance local IPC server + supervisor host.
//!
//! The daemon never resolves its own data directory: it is always started
//! with an explicit `--data-dir` produced by the shared resolution rule in
//! `crate::paths`, so the CLI, the desktop launcher, and the daemon always
//! operate on the same data universe.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use interprocess::local_socket::{ListenerOptions, traits::tokio::Listener as _};
use tokio::sync::watch;

use crate::context::AppContext;
use crate::error::{AppError, Result};
use crate::ipc::protocol::PROTOCOL_VERSION;
use crate::ipc::transport::{load_or_create_token, socket_name, to_name};
use crate::locking::FileLock;
use crate::paths::Paths;
use crate::progress::NullSink;
use crate::runtime::desired::{load_desired_running, should_restore_instances};
use crate::runtime::preflight::prepare_launch_spec;
use crate::supervisor::Supervisor;

pub mod autostart;
pub mod launcher;
pub mod transition;

mod connection;

use connection::handle_connection;
use transition::DaemonTransition;

/// Options controlling daemon startup behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonServeOptions {
    /// Restore instances recorded in `run/desired-state.json` after IPC is ready.
    pub restore_instances: bool,
}

impl DaemonServeOptions {
    pub fn for_paths(paths: &Paths) -> Self {
        Self {
            restore_instances: should_restore_instances(paths),
        }
    }
}

/// Keep both CLI spawns and direct daemon starts out of the installation window.
pub struct UpdateHold {
    _daemon: FileLock,
    _spawn: FileLock,
    pub was_running: bool,
}

pub async fn prepare_update(paths: &Paths) -> Result<UpdateHold> {
    let spawn = {
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || {
            FileLock::acquire(&paths, "daemon-spawn", Duration::from_secs(30))
        })
        .await
        .map_err(|e| AppError::other(format!("Spawn lock task failed: {e}")))??
    };
    let (was_running, daemon) = stop_and_hold(
        paths,
        Duration::from_secs(15),
        Some(DaemonTransition::Restarting),
    )
    .await?;
    Ok(UpdateHold {
        _spawn: spawn,
        _daemon: daemon,
        was_running,
    })
}

/// Run the daemon until shutdown is requested via IPC or OS signal.
///
/// Holds the cross-process `daemon` file lock for its entire lifetime so at
/// most one daemon can exist per data directory.
///
/// This is the direct-start entry (login autostart): it runs the shared
/// legacy import first so a never-migrated data directory is never polluted
/// by default writes, then builds its context exactly like any other
/// frontend. Callers that already hold a context (tests, embedded launches)
/// use [`serve_with`].
pub async fn serve(paths: Paths) -> Result<()> {
    #[cfg(feature = "launcher-import")]
    {
        // Never fatal: a failed import must not wedge the daemon, and the
        // marker makes the attempt idempotent.
        if let Err(err) = crate::migration::import_launcher_data(&paths) {
            log::warn!("Legacy import check failed (ignored): {err}");
        }
    }
    let options = DaemonServeOptions::for_paths(&paths);
    let config = crate::config::AppConfig::load(&paths)?;
    let ctx = AppContext::with_paths(paths, config, Arc::new(NullSink))?;
    serve_with(ctx, options).await
}

/// Run the daemon with an explicit [`AppContext`] (launcher + event sink).
pub async fn serve_with(ctx: AppContext, options: DaemonServeOptions) -> Result<()> {
    let paths = ctx.paths.clone();
    paths.ensure_dirs()?;
    paths.probe_writable()?;

    let daemon_lock = tokio::task::spawn_blocking({
        let paths = paths.clone();
        move || FileLock::acquire(&paths, "daemon", Duration::from_millis(500))
    })
    .await
    .map_err(|e| AppError::other(format!("Daemon lock task failed: {e}")))?
    .map_err(|e| {
        AppError::new(
            e.kind(),
            format!("Another daemon is already running for this data directory ({e})"),
        )
    })?;

    let token = load_or_create_token(&paths)?;
    let name_str = socket_name(&paths);
    let name = to_name(&name_str)?;

    let listener = ListenerOptions::new()
        .name(name)
        .try_overwrite(true)
        .create_tokio()
        .map_err(|e| AppError::daemon_unavailable(format!("Failed to bind daemon socket: {e}")))?;

    // The daemon is live: any transition marker published by whoever stopped
    // the previous daemon (update, data-dir switch) has now played out.
    transition::end(&paths);

    let supervisor = Supervisor::new(paths.clone());
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

    log::info!(
        "Daemon (PID {}) listening on '{}' (protocol v{})",
        std::process::id(),
        name_str,
        PROTOCOL_VERSION
    );

    // Monitor loop for liveness probes and PID rediscovery.
    let monitor_handle = tokio::spawn(supervisor.clone().run_monitor_loop(shutdown_rx.clone()));

    // Restore previously running instances in the background without blocking
    // IPC readiness (GUI/CLI can already query status and stop instances).
    let restore_handle = if options.restore_instances {
        Some(tokio::spawn(restore_desired_instances(
            ctx,
            Arc::clone(&supervisor),
        )))
    } else {
        None
    };

    // OS signal handler (Ctrl+C / SIGTERM when running `astr daemon serve` in foreground).
    {
        let shutdown_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            if wait_for_os_shutdown_signal().await {
                let _ = shutdown_tx.send(true);
            }
        });
    }

    loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accept_result = listener.accept() => {
                let stream = match accept_result {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("Daemon accept error: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let sup = Arc::clone(&supervisor);
                let token = token.clone();
                let mut conn_shutdown = conn_shutdown_rx.clone();
                let shutdown_trigger = shutdown_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_connection(stream, sup, token, &mut conn_shutdown, shutdown_trigger).await {
                        log::debug!("Daemon connection closed: {e}");
                    }
                });
            }
        }
    }

    log::info!("Daemon shutting down; stopping managed instances...");
    supervisor.mark_shutting_down();
    if let Some(handle) = restore_handle {
        handle.abort();
    }

    // Graceful stops resolve their signal target through this IPC listener
    // (each Windows `__ctrlc` helper asks the daemon which PID to signal), so
    // keep accepting connections while instances stop. Tearing the socket down
    // first would silently degrade every graceful stop into a hard kill.
    let sup = Arc::clone(&supervisor);
    let stop_all = tokio::spawn(async move { sup.stop_all().await });
    tokio::pin!(stop_all);
    loop {
        tokio::select! {
            _ = &mut stop_all => break,
            accept_result = listener.accept() => {
                let stream = match accept_result {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("Daemon accept error during shutdown drain: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let sup = Arc::clone(&supervisor);
                let token = token.clone();
                let mut conn_shutdown = conn_shutdown_rx.clone();
                let shutdown_trigger = shutdown_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_connection(stream, sup, token, &mut conn_shutdown, shutdown_trigger).await {
                        log::debug!("Daemon connection closed: {e}");
                    }
                });
            }
        }
    }

    let _ = conn_shutdown_tx.send(true);
    let _ = shutdown_tx.send(true);
    let _ = monitor_handle.await;

    drop(daemon_lock);
    log::info!("Daemon stopped");
    Ok(())
}

/// Bring back instances recorded in `run/desired-state.json` (bounded
/// concurrency so multiple instances do not saturate disk/network at login).
async fn restore_desired_instances(ctx: AppContext, supervisor: Arc<Supervisor>) {
    let mut pending = load_desired_running(&ctx.paths);
    if pending.is_empty() {
        return;
    }
    let manifest = match ctx.manifest() {
        Ok(m) => m,
        Err(err) => {
            log::warn!("Failed to load manifest for instance restore: {err}");
            return;
        }
    };
    pending.retain(|id| manifest.instances.contains_key(id));
    drop(manifest);
    log::info!("Restoring {} desired instance(s)...", pending.len());
    while !pending.is_empty() && !supervisor.is_shutting_down() {
        // Only a surviving Core warrants a retry. Waiting for it must not
        // consume a deployment slot or hold a lock needed by an explicit stop.
        let mut ready = Vec::new();
        pending.retain(|id| match FileLock::core_is_held(&ctx.paths, id) {
            Ok(true) => true,
            Ok(false) => {
                ready.push(id.clone());
                false
            }
            Err(err) => {
                log::warn!("Failed to check Core lock for {id}: {err}");
                false
            }
        });
        futures_util::stream::iter(ready)
            .for_each_concurrent(2, |id| {
                let ctx = &ctx;
                let supervisor = &supervisor;
                async move {
                    if let Err(err) = restore_instance(ctx, supervisor, &id).await {
                        log::warn!("Failed to restore instance {id}: {err}");
                    }
                }
            })
            .await;
        if pending.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let desired = load_desired_running(&ctx.paths);
        let active = supervisor.active_instance_ids();
        pending.retain(|id| desired.contains(id) && !active.contains(id));
    }
}

async fn restore_instance(ctx: &AppContext, supervisor: &Arc<Supervisor>, id: &str) -> Result<()> {
    let spec = {
        // Bound the wait for brief maintenance operations as before.
        let _lock = FileLock::acquire(
            &ctx.paths,
            &format!("instance-{id}"),
            Duration::from_secs(15),
        )?;
        if supervisor.is_shutting_down() || !load_desired_running(&ctx.paths).contains(id) {
            return Ok(());
        }
        FileLock::ensure_core_stopped(&ctx.paths, id)?;
        let mut spec = prepare_launch_spec(ctx, id, ctx.sink(), true).await?;
        crate::runtime::preflight::finalize_runtime_port(&mut spec).await?;
        spec
    };
    supervisor.restore_if_desired(spec).await
}

/// Ask a running daemon to shut down and wait until its lifetime file lock is
/// released (or the timeout elapses). Returns `Ok(false)` when no daemon is running.
pub async fn stop_daemon(paths: &Paths, timeout: Duration) -> Result<bool> {
    Ok(
        stop_and_hold(paths, timeout, Some(DaemonTransition::Stopping))
            .await?
            .0,
    )
}

/// `marker` tells need-daemon clients what is happening while the old daemon
/// goes down: [`DaemonTransition::Stopping`] ends with the shutdown, while
/// [`DaemonTransition::Restarting`] stays published until the replacement
/// daemon is live (see [`transition`]).
async fn stop_and_hold(
    paths: &Paths,
    timeout: Duration,
    marker: Option<DaemonTransition>,
) -> Result<(bool, FileLock)> {
    if let Some(state) = marker {
        transition::begin(paths, state);
    }
    let result = stop_and_hold_inner(paths, timeout).await;
    match marker {
        // A plain stop promises no return: the transition is over the moment
        // the lifetime lock is free (or the attempt has failed).
        None | Some(DaemonTransition::Stopping) => transition::end(paths),
        // A restart promises a replacement: keep the marker so need-daemon
        // operations wait for it instead of racing a duplicate spawn.
        Some(DaemonTransition::Restarting) => {}
    }
    result
}

async fn stop_and_hold_inner(paths: &Paths, timeout: Duration) -> Result<(bool, FileLock)> {
    let deadline = tokio::time::Instant::now() + timeout;
    let was_running =
        if let Some((mut client, _)) = crate::ipc::DaemonClient::checked_session(paths).await? {
            tokio::time::timeout_at(deadline, client.shutdown())
                .await
                .map_err(|_| AppError::daemon_unavailable("Daemon shutdown request timed out"))??;
            true
        } else {
            false
        };
    while tokio::time::Instant::now() < deadline {
        let probe_paths = paths.clone();
        let released = tokio::task::spawn_blocking(move || {
            FileLock::acquire(&probe_paths, "daemon", Duration::from_millis(100))
        })
        .await
        .map_err(|e| AppError::other(format!("Daemon lock probe failed: {e}")))?;
        match released {
            Ok(guard) => return Ok((was_running, guard)),
            Err(e) if e.kind() == crate::error::ErrorKind::InstanceBusy => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    }
    Err(AppError::daemon_unavailable(
        "Daemon did not release its lock before the shutdown timeout",
    ))
}

async fn wait_for_os_shutdown_signal() -> bool {
    #[cfg(unix)]
    {
        let mut sigterm =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => return false,
            };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => true,
            _ = sigterm.recv() => true,
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.is_ok()
    }
}
