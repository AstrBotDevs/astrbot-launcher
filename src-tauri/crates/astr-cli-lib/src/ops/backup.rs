//! Backup creation and restoration flows shared by the CLI and embedded frontends.

use serde::Serialize;

use crate::backup::{create_backup, resolve_restore_backup_input, restore_backup_with_input};
use crate::context::AppContext;
use crate::error::{AppError, Result};
use crate::instance::deploy::ensure_webui_for_version_after_restore;
use crate::locking::FileLock;
use crate::ops::status::ensure_instance_stopped;

#[derive(Debug, Clone, Serialize)]
pub struct RestoreBackupFlowResult {
    pub instance_id: String,
    pub version: String,
}

/// Verify the instance is stopped, take its cross-process lock, and archive `data/`.
pub async fn create_backup_flow(ctx: &AppContext, instance_id: &str, auto: bool) -> Result<String> {
    crate::config::validate_instance_id(instance_id)?;
    // Fail fast when the resource is busy; the guard then moves *into* the
    // blocking task so the lock provably covers the archive even if the
    // outer async task is cancelled while the file work runs.
    let lock = FileLock::try_acquire_instance(&ctx.paths, instance_id)?;
    // Re-verify while holding the lock: an instance must not be able to start
    // between the check and the archive.
    ensure_instance_stopped(ctx, instance_id).await?;
    let paths = ctx.paths.clone();
    let id = instance_id.to_string();
    let path = tokio::task::spawn_blocking(move || {
        let _lock = lock;
        create_backup(&paths, &id, auto)
    })
    .await
    .map_err(|e| AppError::other(format!("Backup task failed: {e}")))??;
    Ok(path)
}

/// Verify the target instance is stopped and restore the archive under the instance lock.
pub async fn restore_backup_data(
    ctx: &AppContext,
    backup: &str,
) -> Result<RestoreBackupFlowResult> {
    let (path, metadata) = resolve_restore_backup_input(&ctx.paths, backup)?;
    let instance_id = metadata.instance_id.clone();
    let lock = FileLock::try_acquire_instance(&ctx.paths, &instance_id)?;
    ensure_instance_stopped(ctx, &instance_id).await?;
    let paths = ctx.paths.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let _lock = lock;
        restore_backup_with_input(&paths, path, metadata)
    })
    .await
    .map_err(|e| AppError::other(format!("Restore task failed: {e}")))??;
    Ok(RestoreBackupFlowResult {
        instance_id: outcome.instance_id,
        version: outcome.version,
    })
}

/// Verify the target instance is stopped, restore the archive, and rebuild matching WebUI assets.
pub async fn restore_backup_flow(
    ctx: &AppContext,
    backup: &str,
) -> Result<RestoreBackupFlowResult> {
    let outcome = restore_backup_data(ctx, backup).await?;
    ensure_webui_for_version_after_restore(ctx, &outcome.instance_id, &outcome.version, ctx.sink())
        .await?;
    Ok(outcome)
}
