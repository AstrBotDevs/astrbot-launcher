//! Instance lifecycle orchestration: create, start, stop, and restart flows
//! coordinating cross-process locks, daemon RPC, and file pipelines.

use std::time::Duration;

use crate::context::AppContext;
use crate::error::{AppError, ErrorKind, Result};
use crate::instance::crud::{
    CreateInstanceOptions, create_instance_with_id, ensure_instance_version,
};
use crate::instance::deploy::deploy_instance;
use crate::instance::types::{InstanceState, RuntimeInstanceInfo};
use crate::ipc::{DaemonClient, DaemonInfo};
use crate::locking::FileLock;
use crate::progress::ProgressEvent;
use crate::runtime::preflight::prepare_launch_spec;

/// How long a start blocked by a busy resource waits for the holder to bring
/// the instance up before falling back to the busy error.
const BUSY_JOIN_WINDOW: Duration = Duration::from_secs(3);

/// Instance start/restart hands the run to the daemon, so a daemon transition
/// in flight (stop/restart/update) must refuse the op up front: the deploy
/// preflight below would otherwise run, only to hit the transition later.
fn refuse_during_daemon_transition(paths: &crate::paths::Paths) -> Result<()> {
    if let Some(reason) = crate::daemon::transition::blocked_reason(paths) {
        return Err(AppError::daemon_unavailable(reason));
    }
    Ok(())
}

pub async fn create_instance(
    ctx: &AppContext,
    mut options: CreateInstanceOptions,
) -> Result<String> {
    ctx.paths.ensure_dirs()?;
    // An empty version means "use the latest installed version, or fetch the
    // latest stable release when nothing is installed yet".
    let version = if options.version.trim().is_empty() {
        match ctx.manifest()?.installed_versions.last() {
            Some(installed) => installed.version.clone(),
            None => {
                crate::github::fetch_latest_stable_release(&ctx.client, &ctx.paths, &ctx.config)
                    .await?
                    .tag_name
            }
        }
    } else {
        options.version.trim().to_string()
    };
    crate::download::ensure_version_archive(
        &ctx.client,
        &ctx.paths,
        &ctx.config,
        &version,
        Some(ctx.sink()),
    )
    .await?;
    options.version = version;
    create_instance_with_id(&ctx.paths, options)
}

pub async fn start_instance(
    ctx: &AppContext,
    instance_id: &str,
    wait: bool,
    on_event: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<RuntimeInstanceInfo> {
    crate::config::validate_instance_id(instance_id)?;
    refuse_during_daemon_transition(&ctx.paths)?;

    // One non-blocking claim both detects the conflict and provides the
    // mutual exclusion: a foreground `astr run`, an upgrade, or another
    // start of the same instance is handled per `join_in_flight_start` —
    // either the concurrent launch is joined (no spurious error) or the
    // unified busy hint is returned. The lock is held only through file/venv
    // preflight so `astr instance stop` can cancel a slow startup without
    // waiting on it — and so the daemon's own launch claim (same lock) can
    // succeed once we hand the run over.
    let mut spec = {
        let _lock = match FileLock::try_acquire(&ctx.paths, &format!("instance-{instance_id}")) {
            Ok(lock) => lock,
            Err(e) => match e.kind() {
                ErrorKind::InstanceBusy => {
                    return join_in_flight_start(ctx, instance_id, wait).await;
                }
                _ => return Err(e),
            },
        };
        FileLock::ensure_core_stopped(&ctx.paths, instance_id)?;
        // Lazy built-in init: a fresh `default` has an empty version; pick
        // one (newest installed, else latest stable) and persist it before
        // deploy consumes it. Deploy then downloads the archive on demand.
        ensure_instance_version(ctx, instance_id).await?;
        deploy_instance(ctx, instance_id, ctx.sink()).await?;
        prepare_launch_spec(ctx, instance_id, ctx.sink(), false).await?
    };
    crate::runtime::preflight::finalize_runtime_port(&mut spec).await?;
    let mut client = DaemonClient::ensure_running_with(&ctx.paths, &ctx.launcher).await?;
    match client.start(spec, wait, on_event).await {
        Ok(info) => Ok(info),
        // The daemon's own launch claim (its restore pass or a queued start)
        // can still beat us to the resource; join that launch the same way.
        Err(e) if e.kind() == ErrorKind::InstanceBusy => {
            join_in_flight_start(ctx, instance_id, wait).await
        }
        Err(e) => Err(e),
    }
}

/// A start found its instance resource held by another operation. Only flows
/// that will actually launch the instance justify waiting: the persisted
/// desired set identifies them (the daemon restore pass and earlier starts
/// record intent there), so a desired instance may merely be mid-launch —
/// join it and report success once the slot reaches Starting/Running. Any
/// other holder (a foreground `astr run`, an upgrade, a repair, ...) leaves
/// the slot Idle and is a genuine conflict: after a bounded wait the unified
/// busy error is returned, exactly as before.
async fn join_in_flight_start(
    ctx: &AppContext,
    instance_id: &str,
    wait: bool,
) -> Result<RuntimeInstanceInfo> {
    if !crate::runtime::desired::load_desired_running(&ctx.paths).contains(instance_id) {
        return Err(AppError::instance_busy(
            instance_id,
            format!("Instance '{instance_id}' is busy: another operation holds its resource"),
        ));
    }
    log::info!("Instance {instance_id} busy at start; joining the in-flight launch");
    let deadline = std::time::Instant::now() + BUSY_JOIN_WINDOW;
    loop {
        if let Ok(Some((mut client, _))) = DaemonClient::checked_session(&ctx.paths).await
            && let Ok(rows) = client.status(Some(instance_id)).await
            && let Some(row) = rows.into_iter().next()
        {
            match row.state {
                InstanceState::Running => return Ok(row),
                InstanceState::Starting if !wait => return Ok(row),
                _ => {}
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(AppError::instance_busy(
                instance_id,
                format!(
                    "Instance '{instance_id}' is busy: the concurrent operation did not \
                     start it within {}s",
                    BUSY_JOIN_WINDOW.as_secs()
                ),
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Ensure the background daemon is running using the context's `astr` binary.
pub async fn ensure_daemon_started(ctx: &AppContext) -> Result<DaemonInfo> {
    refuse_during_daemon_transition(&ctx.paths)?;
    let mut client = DaemonClient::ensure_running_with(&ctx.paths, &ctx.launcher).await?;
    client.ping().await
}

pub async fn stop_instance(
    ctx: &AppContext,
    instance_id: &str,
    force: bool,
    wait: bool,
) -> Result<RuntimeInstanceInfo> {
    crate::config::validate_instance_id(instance_id)?;
    // A foreground (`astr run`) process holds the instance lock for its whole
    // life: the claim fails immediately with the unified busy hint instead of
    // pretending a daemon stop reached it. Holding the lock through the stop
    // also keeps delete/repair from wiping the instance mid-stop.
    let _lock = FileLock::try_acquire_instance(&ctx.paths, instance_id)?;
    let info = match DaemonClient::checked_session(&ctx.paths).await? {
        None => RuntimeInstanceInfo::stopped(instance_id),
        Some((mut client, _)) => client.stop(instance_id, force, wait).await?,
    };
    if info.state == InstanceState::Stopped {
        FileLock::ensure_core_stopped(&ctx.paths, instance_id)?;
    }
    Ok(info)
}

pub async fn restart_instance(
    ctx: &AppContext,
    instance_id: &str,
    wait: bool,
    on_event: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<RuntimeInstanceInfo> {
    crate::config::validate_instance_id(instance_id)?;
    refuse_during_daemon_transition(&ctx.paths)?;

    let spec = {
        let _lock = FileLock::try_acquire_instance(&ctx.paths, instance_id)?;
        // Only the owning daemon can stop a live Core as part of restart.
        if FileLock::core_is_held(&ctx.paths, instance_id)?
            && !super::status::has_active_slot(&ctx.paths, instance_id).await?
        {
            return Err(AppError::instance_running(instance_id));
        }
        // Static launch preparation (deploy + spec assembly). The runtime port
        // availability check happens inside the daemon after the old process
        // has stopped, so a fixed port occupied by the instance itself never
        // trips PortOccupied.
        prepare_launch_spec(ctx, instance_id, ctx.sink(), true).await?
    };

    let mut client = DaemonClient::ensure_running_with(&ctx.paths, &ctx.launcher).await?;
    client.restart(spec, wait, on_event).await
}
