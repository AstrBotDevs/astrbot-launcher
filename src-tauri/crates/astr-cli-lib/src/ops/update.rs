//! Composite instance maintenance flows: version-change update pipeline,
//! guarded deletion, and repair.

use serde::Serialize;

use crate::config::InstanceConfig;
use crate::context::AppContext;
use crate::download::CleanupWarning;
use crate::error::{AppError, Result};
use crate::instance::crud::{
    UpdateInstanceOptions, delete_instance, normalize_instance_host, update_instance,
};
use crate::instance::deploy::repair_instance;
use crate::instance::types::{InstanceState, RepairPreserveScope, RuntimeInstanceInfo};
use crate::ipc::DaemonClient;
use crate::locking::FileLock;
use crate::ops::status::ensure_instance_stopped;
use crate::progress::ProgressEvent;
use crate::runtime::preflight::{finalize_runtime_port, prepare_launch_spec};

/// What an instance update actually needs to do, decided from the real field
/// diff so metadata edits never restart a running instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceUpdatePlan {
    /// No effective change; nothing is written and no process is touched.
    None,
    /// Only name / check-update preference / endpoint changed: update the
    /// manifest without stopping or restarting the instance. Endpoint changes
    /// take effect on the next start.
    MetadataOnly,
    /// Version change: full backup → clear → deploy → restore pipeline, then
    /// restart when the instance was running.
    VersionChange,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateFlowResult {
    pub instance_id: String,
    pub from_version: String,
    pub to_version: String,
    pub plan: InstanceUpdatePlan,
    /// Whether the instance process was restarted as part of this update.
    pub restarted: bool,
    /// True when an endpoint change was applied to a running instance and
    /// therefore only takes effect on the next start.
    pub applies_on_next_start: bool,
    pub state: RuntimeInstanceInfo,
}

/// Decide the update plan from the actual diff between the manifest and the
/// requested options. GUI and CLI share this so both stay consistent.
pub fn plan_instance_update(
    current: &InstanceConfig,
    options: &UpdateInstanceOptions,
) -> InstanceUpdatePlan {
    let version_change = options
        .version
        .as_deref()
        .is_some_and(|v| v != current.version);
    if version_change {
        return InstanceUpdatePlan::VersionChange;
    }
    let metadata_changed = options.name.as_deref().is_some_and(|n| n != current.name)
        || options
            .check_update_enabled
            .is_some_and(|c| c != current.check_update_enabled);
    let endpoint_changed = options
        .host
        .as_deref()
        .is_some_and(|h| normalize_instance_host(h) != current.host)
        || options.port.is_some_and(|p| p != current.port);
    if metadata_changed || endpoint_changed {
        InstanceUpdatePlan::MetadataOnly
    } else {
        InstanceUpdatePlan::None
    }
}

/// Apply instance option changes with the least disruption possible:
/// metadata edits never restart the process; version changes run the full
/// backup/deploy/restore pipeline and restart only when previously running.
pub async fn update_instance_flow(
    ctx: &AppContext,
    instance_id: &str,
    options: UpdateInstanceOptions,
    on_event: &mut (dyn FnMut(ProgressEvent) + Send),
) -> Result<UpdateFlowResult> {
    crate::config::validate_instance_id(instance_id)?;

    // One non-blocking claim both detects the conflict (a foreground
    // `astr run` or another operation) and provides the mutual exclusion —
    // taken *before* any state check so check and mutation cannot interleave
    // with a concurrent start/run. The lock is held for the whole pipeline;
    // it is released explicitly before the daemon restart request below.
    let _lock = FileLock::try_acquire_instance(&ctx.paths, instance_id)?;
    let mut daemon_client = DaemonClient::checked_session(&ctx.paths)
        .await?
        .map(|(client, _)| client);

    let (plan, from_version, endpoint_changed) = {
        let manifest = ctx.manifest()?;
        let current = manifest
            .instances
            .get(instance_id)
            .ok_or_else(|| AppError::instance_not_found(instance_id))?;
        let plan = plan_instance_update(current, &options);
        let endpoint_changed = plan == InstanceUpdatePlan::MetadataOnly
            && (options
                .host
                .as_deref()
                .is_some_and(|h| normalize_instance_host(h) != current.host)
                || options.port.is_some_and(|p| p != current.port));
        (plan, current.version.clone(), endpoint_changed)
    };

    let endpoint_changed_for_result = endpoint_changed;

    let daemon_state = if let Some(client) = daemon_client.as_mut() {
        client
            .status(Some(instance_id))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| AppError::daemon_unavailable("Missing instance status before update"))?
    } else {
        RuntimeInstanceInfo::stopped(instance_id)
    };
    if daemon_state.state == InstanceState::Unknown {
        return Err(AppError::daemon_unavailable(
            "Cannot confirm Core state before update",
        ));
    }
    let was_active = matches!(
        daemon_state.state,
        InstanceState::Running | InstanceState::Starting | InstanceState::Stopping
    );

    if !was_active {
        FileLock::ensure_core_stopped(&ctx.paths, instance_id)?;
    }

    match plan {
        InstanceUpdatePlan::None => {
            // Nothing to do; report the live state untouched.
            Ok(UpdateFlowResult {
                instance_id: instance_id.to_string(),
                from_version: from_version.clone(),
                to_version: from_version,
                plan,
                restarted: false,
                applies_on_next_start: false,
                state: daemon_state,
            })
        }
        InstanceUpdatePlan::MetadataOnly => {
            update_instance(ctx, instance_id, options, ctx.sink()).await?;
            let to_version = ctx
                .manifest()?
                .instances
                .get(instance_id)
                .map(|i| i.version.clone())
                .unwrap_or_default();
            Ok(UpdateFlowResult {
                instance_id: instance_id.to_string(),
                from_version,
                to_version,
                plan,
                restarted: false,
                // A running instance keeps its current endpoint until the
                // next start; say so explicitly.
                applies_on_next_start: was_active && endpoint_changed_for_result,
                state: daemon_state,
            })
        }
        InstanceUpdatePlan::VersionChange => {
            if was_active && let Some(client) = daemon_client.as_mut() {
                let stopped = client.stop(instance_id, false, true).await?;
                if stopped.state != InstanceState::Stopped || stopped.instance_id != instance_id {
                    return Err(AppError::daemon_unavailable(
                        "Daemon did not confirm shutdown before update",
                    ));
                }
                FileLock::ensure_core_stopped(&ctx.paths, instance_id)?;
            }

            update_instance(ctx, instance_id, options, ctx.sink()).await?;

            let to_version = ctx
                .manifest()?
                .instances
                .get(instance_id)
                .map(|i| i.version.clone())
                .unwrap_or_default();

            let state = if was_active {
                let mut spec = prepare_launch_spec(ctx, instance_id, ctx.sink(), false).await?;
                finalize_runtime_port(&mut spec).await?;
                // The daemon takes the same lock when reserving the new run.
                drop(_lock);
                let client = daemon_client.as_mut().ok_or_else(|| {
                    AppError::daemon_unavailable("Missing daemon session during restart")
                })?;
                client.start(spec, true, on_event).await?
            } else {
                RuntimeInstanceInfo::stopped(instance_id)
            };

            Ok(UpdateFlowResult {
                instance_id: instance_id.to_string(),
                from_version,
                to_version,
                plan,
                restarted: was_active,
                applies_on_next_start: false,
                state,
            })
        }
    }
}

pub async fn delete_instance_flow(
    ctx: &AppContext,
    instance_id: &str,
) -> Result<Vec<CleanupWarning>> {
    crate::config::validate_instance_id(instance_id)?;
    // The built-in instance can never be removed — reject before touching
    // locks, the daemon, or the manifest.
    if crate::instance::crud::is_reserved_instance_id(instance_id) {
        return Err(AppError::other(format!(
            "The built-in instance '{}' cannot be removed",
            crate::paths::DEFAULT_INSTANCE_ID
        )));
    }
    // Claim the resource first (fail fast when busy), then re-verify the
    // instance is actually stopped *inside* the lock so nothing can start
    // between the check and the delete.
    let _lock = FileLock::try_acquire_instance(&ctx.paths, instance_id)?;
    ensure_instance_stopped(ctx, instance_id).await?;
    let warnings = delete_instance(&ctx.paths, instance_id)?;
    if let Err(err) = crate::runtime::desired::remove_desired_instance(&ctx.paths, instance_id) {
        log::warn!("Failed to remove {instance_id} from desired running state: {err}");
    }
    Ok(warnings)
}

pub async fn repair_instance_flow(
    ctx: &AppContext,
    instance_id: &str,
    scope: RepairPreserveScope,
) -> Result<()> {
    crate::config::validate_instance_id(instance_id)?;
    // Claim first (fail fast when busy), re-verify stopped inside the lock.
    let _lock = FileLock::try_acquire_instance(&ctx.paths, instance_id)?;
    ensure_instance_stopped(ctx, instance_id).await?;
    repair_instance(ctx, instance_id, scope, ctx.sink()).await
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::instance::crud::UpdateInstanceOptions;

    fn current() -> InstanceConfig {
        InstanceConfig {
            name: "demo".to_string(),
            version: "v3.5.0".to_string(),
            host: "127.0.0.1".to_string(),
            port: 6185,
            check_update_enabled: true,
        }
    }

    #[test]
    fn plan_is_none_for_noop_and_identical_fields() {
        let current = current();
        assert_eq!(
            plan_instance_update(&current, &UpdateInstanceOptions::default()),
            InstanceUpdatePlan::None
        );
        // Re-applying the exact same values is still a no-op.
        let same = UpdateInstanceOptions {
            name: Some("demo".to_string()),
            version: Some("v3.5.0".to_string()),
            host: Some("127.0.0.1".to_string()),
            port: Some(6185),
            check_update_enabled: Some(true),
        };
        assert_eq!(
            plan_instance_update(&current, &same),
            InstanceUpdatePlan::None
        );
    }

    #[test]
    fn plan_is_metadata_only_for_name_and_endpoint_changes() {
        let current = current();

        let rename = UpdateInstanceOptions {
            name: Some("renamed".to_string()),
            ..UpdateInstanceOptions::default()
        };
        assert_eq!(
            plan_instance_update(&current, &rename),
            InstanceUpdatePlan::MetadataOnly
        );

        let port_change = UpdateInstanceOptions {
            port: Some(6199),
            ..UpdateInstanceOptions::default()
        };
        assert_eq!(
            plan_instance_update(&current, &port_change),
            InstanceUpdatePlan::MetadataOnly
        );

        let host_change = UpdateInstanceOptions {
            host: Some("0.0.0.0".to_string()),
            ..UpdateInstanceOptions::default()
        };
        assert_eq!(
            plan_instance_update(&current, &host_change),
            InstanceUpdatePlan::MetadataOnly
        );
    }

    #[test]
    fn plan_is_version_change_even_with_metadata_changes() {
        let current = current();
        let options = UpdateInstanceOptions {
            name: Some("renamed".to_string()),
            version: Some("v3.6.0".to_string()),
            ..UpdateInstanceOptions::default()
        };
        assert_eq!(
            plan_instance_update(&current, &options),
            InstanceUpdatePlan::VersionChange
        );
    }

    #[test]
    fn plan_treats_normalized_host_equal_host_as_noop() {
        let current = InstanceConfig {
            host: "127.0.0.1".to_string(),
            ..current()
        };
        // normalize_instance_host may adjust the representation; an equal
        // normalized endpoint must not register as a change.
        let same_host = UpdateInstanceOptions {
            host: Some("127.0.0.1".to_string()),
            ..UpdateInstanceOptions::default()
        };
        assert_eq!(
            plan_instance_update(&current, &same_host),
            InstanceUpdatePlan::None
        );
    }
}
