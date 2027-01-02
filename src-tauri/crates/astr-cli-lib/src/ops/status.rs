//! Read-only status aggregation merging manifest config and daemon runtime state.

use std::collections::BTreeSet;

use crate::backup::pending_auto_backups_by_instance_in;
use crate::context::AppContext;
use crate::error::Result;
use crate::instance::types::{InstanceState, InstanceStatus, RuntimeInstanceInfo};
use crate::ipc::DaemonClient;
use crate::ipc::client::PROBE_TIMEOUT;
use crate::ipc::protocol::{DaemonHealth, DaemonInfo};
use crate::ipc::transport::socket_name;
use crate::locking::FileLock;
use crate::paths::Paths;

/// Merge manifest configuration with daemon runtime state.
///
/// Daemon reachability is assessed with a bounded, read-only probe that never
/// spawns the daemon and never triggers restore. When the daemon is the
/// designated runtime but cannot be queried, managed instances are reported
/// as [`InstanceState::Unknown`] — never silently `Stopped`, so destructive
/// flows (delete/restore/clear) refuse to proceed on unverifiable state.
/// A foreground (`astr run`) session never registers anywhere global: it is
/// visible here purely through the per-instance lock it holds for its whole
/// lifetime, which surfaces as `busy`.
pub async fn collect_status(
    ctx: &AppContext,
    instance_id: Option<&str>,
) -> Result<Vec<InstanceStatus>> {
    Ok(collect_status_snapshot(ctx, instance_id).await?.1)
}

/// Health and instance slots from one authenticated connection.
pub async fn collect_status_snapshot(
    ctx: &AppContext,
    instance_id: Option<&str>,
) -> Result<(DaemonInfo, Vec<InstanceStatus>)> {
    if let Some(id) = instance_id {
        crate::config::validate_instance_id(id)?;
    }
    let manifest = ctx.manifest()?;

    let (health, slots) = runtime_snapshot(&ctx.paths, true, instance_id).await;
    let daemon_uncertain = health.health == DaemonHealth::Unhealthy;
    let runtime_map: std::collections::BTreeMap<_, _> = slots
        .into_iter()
        .map(|r| (r.instance_id.clone(), r))
        .collect();

    // The interrupted-upgrade signal is the pending auto-backup itself: the
    // upgrade pipeline leaves the archive on disk until its data is restored
    // or the user deletes it, and refuses to run again while it exists. One
    // directory scan therefore drives both the hint and the guard, so the two
    // can never disagree.
    let pending_backups: BTreeSet<String> =
        pending_auto_backups_by_instance_in(&ctx.paths.backups_dir())
            .into_keys()
            .collect();

    let mut rows: Vec<InstanceStatus> = manifest
        .instances
        .iter()
        .filter(|(id, _)| instance_id.is_none_or(|wanted| wanted == id.as_str()))
        .map(|(id, inst)| {
            let rt = runtime_map.get(id);
            let rt_active = rt.is_some_and(|r| r.state != InstanceState::Stopped);
            // A surviving Unix Core can outlive its daemon. A replacement
            // daemon has no slot for it and cannot safely signal it.
            let untracked = !rt_active && FileLock::core_is_held(&ctx.paths, id).unwrap_or(true);
            // A daemon slot only owns the instance while it is actually
            // Starting/Live/Stopping; a stale history slot is display-only.
            let (state, pid, port) = match rt {
                Some(r) if r.state != InstanceState::Stopped => {
                    (r.state, r.pid, if r.port > 0 { r.port } else { inst.port })
                }
                _ if daemon_uncertain || untracked => {
                    // Cannot confirm the managed process is down: refuse to
                    // report `Stopped` so dangerous ops stay blocked. Foreground
                    // sessions never change this: they hold the instance lock,
                    // so destructive callers are rejected by the lock.
                    (InstanceState::Unknown, None, inst.port)
                }
                _ => (InstanceState::Stopped, None, inst.port),
            };

            // The per-instance OS lock probe is authoritative for "the
            // resource is held". A probe failure must never read as "free",
            // so it defaults to busy: the buttons it gates would fail at
            // `try_acquire` anyway, and an interrupted-upgrade hint is safer
            // suppressed than shown for a still-running operation.
            let lock_name = format!("instance-{id}");
            let busy = untracked || FileLock::is_held(&ctx.paths, &lock_name).unwrap_or(true);
            // A pending backup only surfaces as "interrupted upgrade" when no
            // operation holds the resource: while the lock is held the upgrade
            // is simply still running (this process or another, e.g. the CLI).
            let pending_auto_backup = pending_backups.contains(id) && !busy;

            InstanceStatus {
                id: id.clone(),
                name: inst.name.clone(),
                state,
                pid,
                port,
                version: inst.version.clone(),
                dashboard_enabled: rt
                    .filter(|_| rt_active)
                    .map(|r| r.dashboard_enabled)
                    .unwrap_or_else(|| crate::instance::crud::is_dashboard_enabled(&ctx.paths, id)),
                configured_host: inst.host.clone(),
                configured_port: inst.port,
                check_update_enabled: inst.check_update_enabled,
                pending_auto_backup,
                busy,
                run_id: rt.filter(|_| rt_active).and_then(|r| r.run_id),
            }
        })
        .collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((health, rows))
}

/// Read-only daemon health assessment (global resource, shared by GUI and CLI).
///
/// Bounded by [`PROBE_TIMEOUT`]; never spawns the daemon, never writes the IPC
/// token, never touches runtime state, and therefore cannot trigger instance
/// restore. `Offline` is a legal state and carries no reason; `Unhealthy`
/// keeps the concrete failure for diagnostics.
pub async fn daemon_health(paths: &Paths) -> DaemonInfo {
    runtime_snapshot(paths, false, None).await.0
}

async fn runtime_snapshot(
    paths: &Paths,
    include_slots: bool,
    instance_id: Option<&str>,
) -> (DaemonInfo, Vec<RuntimeInstanceInfo>) {
    let base = DaemonInfo {
        health: DaemonHealth::Offline,
        health_reason: None,
        transition: crate::daemon::transition::current(paths),
        pid: None,
        daemon_version: None,
        socket_name: socket_name(paths),
    };

    let read = async {
        let Some((mut client, pong)) = DaemonClient::checked_session(paths).await? else {
            return Ok::<_, crate::error::AppError>(None);
        };
        let slots = if include_slots {
            client.status(instance_id).await?
        } else {
            Vec::new()
        };
        Ok(Some((pong, slots)))
    };
    let info = match tokio::time::timeout(PROBE_TIMEOUT, read).await {
        Ok(Ok(Some((mut pong, slots)))) => {
            pong.socket_name = base.socket_name;
            return (pong, slots);
        }
        Ok(Ok(None)) => return (base, Vec::new()),
        Ok(Err(e)) => unhealthy(base, e.to_string()),
        Err(_) => unhealthy(
            base,
            format!("Daemon status timed out after {PROBE_TIMEOUT:?}"),
        ),
    };
    // Unreachable daemon: no pid is surfaced (owner-metadata fallbacks were
    // removed); Unhealthy semantics keep destructive ops blocked either way.
    (info, Vec::new())
}

fn unhealthy(mut info: DaemonInfo, reason: String) -> DaemonInfo {
    info.health = DaemonHealth::Unhealthy;
    info.health_reason = Some(reason);
    info
}

/// Only daemon-owned runs can be stopped through IPC. Fail closed on probe errors.
pub async fn active_instance_ids(paths: &Paths) -> Result<Vec<String>> {
    let (health, slots) = runtime_snapshot(paths, true, None).await;
    if health.health == DaemonHealth::Unhealthy {
        return Err(crate::error::AppError::daemon_unavailable(
            health
                .health_reason
                .unwrap_or_else(|| "Daemon unavailable".into()),
        ));
    }
    Ok(slots
        .into_iter()
        .filter(|s| s.state != InstanceState::Stopped)
        .map(|s| s.instance_id)
        .collect())
}

/// Directory changes and manifest rebuilds must also exclude foreground runs.
pub async fn busy_instance_ids(ctx: &AppContext) -> Result<Vec<String>> {
    let mut ids = active_instance_ids(&ctx.paths).await?;
    for id in ctx.manifest()?.instances.keys() {
        if !ids.contains(id)
            && (FileLock::is_held(&ctx.paths, &format!("instance-{id}"))?
                || FileLock::core_is_held(&ctx.paths, id)?)
        {
            ids.push(id.clone());
        }
    }
    Ok(ids)
}

/// Live daemon slots plus the daemon pid, for background log-stream discovery
/// (desktop shell). Returns `None` when the daemon cannot be queried —
/// offline *or* unhealthy — so callers keep their current tasks until an
/// authoritative answer arrives; `Some((daemon_pid, slots))` otherwise.
pub async fn collect_daemon_slots(
    paths: &Paths,
) -> Option<(Option<u32>, Vec<RuntimeInstanceInfo>)> {
    let (info, slots) = runtime_snapshot(paths, true, None).await;
    (info.health == DaemonHealth::Healthy).then_some((info.pid, slots))
}

/// Verify that no daemon-managed run is active.
///
/// Foreground exclusion is NOT this function's job: callers that mutate the
/// instance hold (or fail to acquire) its exclusive lock, which a foreground
/// `astr run` holds for its entire lifetime. Check both the daemon slot
/// and the independent Core lock, including when the daemon is offline.
/// When the daemon cannot be queried at all this returns an error instead of
/// assuming the instance is stopped — destructive callers (delete, restore,
/// clear, repair) must not proceed on unverifiable state.
pub async fn ensure_instance_stopped(ctx: &AppContext, instance_id: &str) -> Result<()> {
    crate::config::validate_instance_id(instance_id)?;
    if has_active_slot(&ctx.paths, instance_id).await? {
        return Err(crate::error::AppError::instance_running(instance_id));
    }
    FileLock::ensure_core_stopped(&ctx.paths, instance_id)
}

pub(super) async fn has_active_slot(paths: &Paths, id: &str) -> Result<bool> {
    let Some((mut client, _)) = DaemonClient::checked_session(paths).await? else {
        return Ok(false);
    };
    Ok(client
        .status(Some(id))
        .await?
        .iter()
        .any(|info| info.state != InstanceState::Stopped))
}
