//! Backup domain: creation, restore, and the repository.

mod archive;
mod filter;
mod repo;
mod types;

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{AppManifest, resolve_backup_path, validate_instance_id};
use crate::error::{AppError, Result};
use crate::paths::Paths;

pub(crate) use repo::pending_auto_backups_by_instance_in;
pub use repo::{delete_backup, find_pending_auto_backup, list_backups};
pub use types::{BackupInfo, BackupMetadata};

use archive::{extract_backup_to_instance, is_tar_gz, read_backup_metadata};
use filter::{parse_entry_rel_path, path_contains_pycache};

/// Create a backup of an instance's `core/data` directory.
///
/// When `auto_generated` is `true`, the backup is tagged in metadata and
/// cleaned up automatically after a successful restore.
pub fn create_backup(paths: &Paths, instance_id: &str, auto_generated: bool) -> Result<String> {
    log::info!("Creating backup for instance {}", instance_id);
    validate_instance_id(instance_id)?;
    let manifest = AppManifest::load(paths)?;
    let instance = manifest
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?;

    let data_dir = paths.instance_core_dir(instance_id).join("data");
    if !data_dir.exists() {
        return Err(AppError::backup("No data directory to back up"));
    }

    archive::create_backup_archive(paths, instance, instance_id, auto_generated)
}

pub(crate) fn cleanup_auto_backup(backup_path: &Path, operation_name: &str) {
    if let Err(e) = fs::remove_file(backup_path) {
        log::warn!(
            "{} succeeded, but failed to delete auto-generated backup {:?}: {}",
            operation_name,
            backup_path,
            e
        );
    } else {
        log::info!(
            "Deleted auto-generated backup after successful {}: {:?}",
            operation_name,
            backup_path
        );
    }
}

pub fn resolve_restore_backup_input(
    paths: &Paths,
    backup_path: &str,
) -> Result<(PathBuf, BackupMetadata)> {
    log::info!("Restoring backup from {:?}", backup_path);
    let backup_path = resolve_backup_path(paths, backup_path, true)?;
    let metadata = read_backup_metadata(&backup_path)?;
    Ok((backup_path, metadata))
}

/// Outcome of a successful data restore; the caller uses it to drive the
/// follow-up WebUI asset preparation step.
#[derive(Debug, Clone)]
pub struct RestoreOutcome {
    pub instance_id: String,
    pub version: String,
}

/// Restore a full backup into an existing instance.
pub fn restore_backup_with_input(
    paths: &Paths,
    backup_path: PathBuf,
    metadata: BackupMetadata,
) -> Result<RestoreOutcome> {
    let manifest = AppManifest::load(paths)?;
    if !manifest
        .installed_versions
        .iter()
        .any(|v| v.version == metadata.version)
    {
        return Err(AppError::version_not_found(&metadata.version));
    }

    let instance_id = &metadata.instance_id;
    if !manifest.instances.contains_key(instance_id) {
        return Err(AppError::instance_not_found(instance_id));
    }

    let instance_dir = paths.instance_dir(instance_id);
    let core_dir = paths.instance_core_dir(instance_id);

    extract_backup_to_instance(&backup_path, &instance_dir, &core_dir)?;

    AppManifest::update(paths, |manifest| {
        if let Some(instance) = manifest.instances.get_mut(instance_id) {
            instance.version = metadata.version.clone();
        }
        Ok(())
    })?;

    if metadata.auto_generated {
        cleanup_auto_backup(&backup_path, "restore");
    }

    Ok(RestoreOutcome {
        instance_id: metadata.instance_id.clone(),
        version: metadata.version.clone(),
    })
}

/// Restore only `data/` from a backup to an existing instance.
pub fn restore_data_to_instance(paths: &Paths, backup_path: &str, instance_id: &str) -> Result<()> {
    validate_instance_id(instance_id)?;

    let backup_path = resolve_backup_path(paths, backup_path, true)?;
    let metadata = read_backup_metadata(&backup_path)?;
    let core_dir = paths.instance_core_dir(instance_id);

    let routing = |raw_path: &str| -> Option<PathBuf> {
        let relative = parse_entry_rel_path(raw_path)?;
        if !relative.starts_with("data") {
            return None;
        }
        if path_contains_pycache(&relative) {
            return None;
        }

        Some(core_dir.join(&relative))
    };

    if is_tar_gz(&backup_path) {
        crate::archive::extract_tar_gz_mapped(&backup_path, &core_dir, routing, None)
    } else {
        crate::archive::extract_zip_mapped(&backup_path, &core_dir, routing, None)
    }
    .map_err(|e| AppError::backup(format!("Failed to restore backup data: {e}")))?;

    if metadata.auto_generated {
        cleanup_auto_backup(&backup_path, "data restore");
    }

    Ok(())
}
