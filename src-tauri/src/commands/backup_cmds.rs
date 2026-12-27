use astr_cli_lib::backup::{
    BackupInfo, delete_backup as core_delete_backup, list_backups as core_list_backups,
};
use astr_cli_lib::instance::deploy::ensure_webui_for_version_after_restore;
use astr_cli_lib::ops::{create_backup_flow, restore_backup_data};
use serde::Serialize;
use tauri::State;

use crate::commands::{AppState, refreshed_ctx};
use crate::error::{AppError, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WebuiRestoreStatus {
    Available,
    Failed { message: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreBackupResult {
    pub instance_id: String,
    pub webui: WebuiRestoreStatus,
}

#[tauri::command]
pub async fn list_backups(state: State<'_, AppState>) -> Result<Vec<BackupInfo>> {
    let paths = state.ctx.read().await.paths.clone();
    tokio::task::spawn_blocking(move || core_list_backups(&paths))
        .await
        .map_err(|e| AppError::process(format!("List backups task failed: {e}")))?
        .map_err(Into::into)
}

#[tauri::command]
pub async fn create_backup(state: State<'_, AppState>, instance_id: String) -> Result<String> {
    let ctx = refreshed_ctx(&state).await?;
    create_backup_flow(&ctx, &instance_id, false)
        .await
        .map_err(Into::into)
}

#[tauri::command]
pub async fn restore_backup(
    state: State<'_, AppState>,
    backup_path: String,
) -> Result<RestoreBackupResult> {
    let ctx = refreshed_ctx(&state).await?;
    let outcome = restore_backup_data(&ctx, &backup_path).await?;

    let webui = match ensure_webui_for_version_after_restore(
        &ctx,
        &outcome.instance_id,
        &outcome.version,
        ctx.sink(),
    )
    .await
    {
        Ok(()) => WebuiRestoreStatus::Available,
        Err(err) => {
            log::warn!(
                "WebUI preparation failed after restoring {}: {err}",
                outcome.instance_id
            );
            WebuiRestoreStatus::Failed {
                message: err.to_string(),
            }
        }
    };

    Ok(RestoreBackupResult {
        instance_id: outcome.instance_id,
        webui,
    })
}

#[tauri::command]
pub async fn delete_backup(state: State<'_, AppState>, backup_path: String) -> Result<()> {
    let paths = state.ctx.read().await.paths.clone();
    tokio::task::spawn_blocking(move || core_delete_backup(&paths, &backup_path))
        .await
        .map_err(|e| AppError::process(format!("Delete backup task failed: {e}")))??;
    Ok(())
}

/// Retry preparing (or reusing) WebUI assets for an instance's current version.
#[tauri::command]
pub async fn prepare_instance_webui(state: State<'_, AppState>, instance_id: String) -> Result<()> {
    let ctx = refreshed_ctx(&state).await?;
    let version = ctx
        .manifest()?
        .instances
        .get(&instance_id)
        .map(|inst| inst.version.clone())
        .ok_or_else(|| astr_cli_lib::error::AppError::instance_not_found(&instance_id))?;
    ensure_webui_for_version_after_restore(&ctx, &instance_id, &version, ctx.sink())
        .await
        .map_err(Into::into)
}
