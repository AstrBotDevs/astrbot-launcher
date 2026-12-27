use crate::events::LogEntryPayload;
use astr_cli_lib::config::{DEFAULT_INSTANCE_HOST, validate_instance_id};
use astr_cli_lib::daemon::transition::DaemonTransition;
use astr_cli_lib::download::CleanupWarning;
use astr_cli_lib::instance::InstanceStatus;
use astr_cli_lib::instance::cleanup::{
    clear_instance_data as core_clear_instance_data,
    clear_instance_venv as core_clear_instance_venv, clear_pycache as core_clear_pycache,
};
use astr_cli_lib::instance::crud::{CreateInstanceOptions, UpdateInstanceOptions};
use astr_cli_lib::instance::rebuild::RebuildInstanceManifestResult;
use astr_cli_lib::instance::types::RepairPreserveScope;
use astr_cli_lib::instance::webui_session::WebuiSessionInfo;
use astr_cli_lib::ipc::DaemonClient;
use astr_cli_lib::ipc::DaemonHealth;
use astr_cli_lib::locking::FileLock;
use astr_cli_lib::ops::{
    InstanceUpdatePlan, create_instance as core_create_instance, delete_instance_flow,
    ensure_instance_stopped, rebuild_instance_manifest_flow, repair_instance_flow,
    restart_instance as core_restart_instance, start_instance as core_start_instance,
    stop_instance as core_stop_instance, update_instance_flow,
};
use astr_cli_lib::supervisor::logs::read_logs_from_disk;
use serde::Serialize;
use tauri::State;

use crate::commands::{AppState, refreshed_ctx};
use crate::error::{AppError, Result};

#[derive(Debug, Clone, Serialize)]
pub struct DaemonHealthView {
    health: DaemonHealth,
    #[serde(skip_serializing_if = "Option::is_none")]
    health_reason: Option<String>,
    /// Daemon stop/restart in flight (the daemon cannot be reached yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    transition: Option<DaemonTransition>,
}

/// One high-frequency status fetch: the daemon health (from the same
/// authenticated connection as the slots) plus every merged instance row, so
/// the frontend's per-page consumers share a single daemon probe per cycle.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceListSnapshot {
    pub daemon: DaemonHealthView,
    pub instances: Vec<InstanceStatus>,
}

#[tauri::command]
pub async fn list_instances(state: State<'_, AppState>) -> Result<InstanceListSnapshot> {
    let ctx = state.ctx.read().await;
    let (daemon, instances) = astr_cli_lib::ops::collect_status_snapshot(&ctx, None).await?;
    Ok(InstanceListSnapshot {
        daemon: DaemonHealthView {
            health: daemon.health,
            health_reason: daemon.health_reason,
            transition: daemon.transition,
        },
        instances,
    })
}

#[tauri::command]
pub async fn get_instance_logs(
    state: State<'_, AppState>,
    instance_id: String,
    tail: Option<usize>,
) -> Result<Vec<LogEntryPayload>> {
    validate_instance_id(&instance_id)?;
    let paths = state.ctx.read().await.paths.clone();
    let count = tail.unwrap_or(200);
    tokio::task::spawn_blocking(move || {
        read_logs_from_disk(&paths.instance_logs_dir(&instance_id), count).map(|lines| {
            lines
                .into_iter()
                .map(|line| LogEntryPayload::from_instance(&instance_id, line))
                .collect()
        })
    })
    .await
    .map_err(|e| AppError::process(format!("Read logs task failed: {e}")))?
    .map_err(Into::into)
}

#[tauri::command]
pub async fn create_instance(
    state: State<'_, AppState>,
    name: String,
    version: String,
    port: Option<u16>,
) -> Result<String> {
    let ctx = refreshed_ctx(&state).await?;
    core_create_instance(
        &ctx,
        CreateInstanceOptions {
            id: None,
            name,
            version,
            host: DEFAULT_INSTANCE_HOST.to_string(),
            port: port.unwrap_or(0),
        },
    )
    .await
    .map_err(Into::into)
}

#[tauri::command]
pub async fn delete_instance(
    state: State<'_, AppState>,
    instance_id: String,
) -> Result<Vec<CleanupWarning>> {
    let ctx = refreshed_ctx(&state).await?;
    delete_instance_flow(&ctx, &instance_id)
        .await
        .map_err(Into::into)
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstanceRequest {
    pub name: Option<String>,
    pub version: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub check_update_enabled: Option<bool>,
}

#[derive(Serialize)]
pub struct UpdateResult {
    plan: InstanceUpdatePlan,
    applies_on_next_start: bool,
}

#[tauri::command]
pub async fn update_instance(
    state: State<'_, AppState>,
    instance_id: String,
    request: UpdateInstanceRequest,
) -> Result<UpdateResult> {
    let ctx = refreshed_ctx(&state).await?;
    // The daemon's start progress is `deploy`-kind only; the GUI sink
    // forwards `download` progress, which flows through `ctx.sink()` inside
    // the core flow itself — so there is nothing to bridge here.
    let result = update_instance_flow(
        &ctx,
        &instance_id,
        UpdateInstanceOptions {
            name: request.name,
            version: request.version,
            host: request.host,
            port: request.port,
            check_update_enabled: request.check_update_enabled,
        },
        &mut |_| {},
    )
    .await?;
    Ok(UpdateResult {
        plan: result.plan,
        applies_on_next_start: result.applies_on_next_start,
    })
}

#[tauri::command]
pub async fn start_instance(state: State<'_, AppState>, instance_id: String) -> Result<u16> {
    let ctx = refreshed_ctx(&state).await?;
    let info = core_start_instance(&ctx, &instance_id, true, &mut |_| {}).await?;
    Ok(info.port)
}

#[tauri::command]
pub async fn restart_instance(state: State<'_, AppState>, instance_id: String) -> Result<u16> {
    let ctx = refreshed_ctx(&state).await?;
    let info = core_restart_instance(&ctx, &instance_id, true, &mut |_| {}).await?;
    Ok(info.port)
}

#[tauri::command]
pub async fn stop_instance(state: State<'_, AppState>, instance_id: String) -> Result<()> {
    let ctx = refreshed_ctx(&state).await?;
    core_stop_instance(&ctx, &instance_id, false, true).await?;
    Ok(())
}

#[tauri::command]
pub async fn get_instance_webui_session(
    state: State<'_, AppState>,
    instance_id: String,
) -> Result<WebuiSessionInfo> {
    let paths = state.ctx.read().await.paths.clone();
    let mut client = DaemonClient::connect_existing(&paths)
        .await?
        .ok_or_else(AppError::instance_not_running)?;
    client.webui_session(&instance_id).await.map_err(Into::into)
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockCheckTarget {
    InstanceData,
    BackupCreate,
    BackupRestore,
    InstanceUpgrade,
}

#[tauri::command]
pub async fn check_lock(
    state: State<'_, AppState>,
    target: LockCheckTarget,
    instance_id: Option<String>,
    backup_path: Option<String>,
) -> Result<()> {
    let ctx = refreshed_ctx(&state).await?;
    let id = match target {
        LockCheckTarget::BackupRestore => {
            let raw = backup_path
                .as_deref()
                .ok_or_else(|| AppError::other("check_lock 缺少 backup_path"))?;
            let (_, meta) = astr_cli_lib::backup::resolve_restore_backup_input(&ctx.paths, raw)?;
            meta.instance_id
        }
        LockCheckTarget::InstanceData
        | LockCheckTarget::BackupCreate
        | LockCheckTarget::InstanceUpgrade => {
            instance_id.ok_or_else(|| AppError::other("check_lock 缺少 instance_id"))?
        }
    };
    validate_instance_id(&id)?;
    ensure_instance_stopped(&ctx, &id).await?;
    let data_dir = ctx.paths.instance_core_dir(&id).join("data");
    astr_cli_lib::proc::ensure_target_files_unlocked(&data_dir, &ctx.config).map_err(Into::into)
}

async fn with_stopped_instance_lock<T>(
    ctx: &astr_cli_lib::context::AppContext,
    instance_id: &str,
    f: impl FnOnce(&astr_cli_lib::paths::Paths, &str) -> astr_cli_lib::error::Result<T>,
) -> Result<T> {
    validate_instance_id(instance_id)?;
    // Claim the resource (fail fast when busy), then re-verify the instance
    // is still stopped with the lock held: the pre-lock check alone leaves a
    // window where the instance could start.
    let _lock = FileLock::try_acquire_instance(&ctx.paths, instance_id)?;
    ensure_instance_stopped(ctx, instance_id).await?;
    f(&ctx.paths, instance_id).map_err(Into::into)
}

#[tauri::command]
pub async fn clear_instance_data(state: State<'_, AppState>, instance_id: String) -> Result<()> {
    let ctx = refreshed_ctx(&state).await?;
    with_stopped_instance_lock(&ctx, &instance_id, core_clear_instance_data).await
}

#[tauri::command]
pub async fn clear_instance_venv(state: State<'_, AppState>, instance_id: String) -> Result<()> {
    let ctx = refreshed_ctx(&state).await?;
    with_stopped_instance_lock(&ctx, &instance_id, core_clear_instance_venv).await
}

#[tauri::command]
pub async fn clear_pycache(state: State<'_, AppState>, instance_id: String) -> Result<()> {
    let ctx = refreshed_ctx(&state).await?;
    with_stopped_instance_lock(&ctx, &instance_id, core_clear_pycache).await
}

#[tauri::command]
pub async fn repair_instance(
    state: State<'_, AppState>,
    instance_id: String,
    preserve_scope: RepairPreserveScope,
) -> Result<()> {
    let ctx = refreshed_ctx(&state).await?;
    repair_instance_flow(&ctx, &instance_id, preserve_scope)
        .await
        .map_err(Into::into)
}

#[tauri::command]
pub async fn rebuild_instance_manifest(
    state: State<'_, AppState>,
) -> Result<RebuildInstanceManifestResult> {
    // The busy guard lives in the core flow, shared with `astr instance rebuild`.
    let ctx = state.ctx.read().await.clone();
    rebuild_instance_manifest_flow(&ctx)
        .await
        .map_err(Into::into)
}

#[tauri::command]
pub async fn open_instance_core_folder(
    state: State<'_, AppState>,
    instance_id: String,
) -> Result<()> {
    validate_instance_id(&instance_id)?;
    let core_dir = {
        let ctx = state.ctx.read().await;
        ctx.paths.instance_core_dir(&instance_id)
    };
    if !core_dir.is_dir() {
        return Err(AppError::other(
            "实例 core 文件夹不存在，可以尝试先运行一次实例后再打开。",
        ));
    }
    tauri_plugin_opener::open_path(&core_dir, None::<&str>).map_err(|e| AppError::io(e.to_string()))
}
