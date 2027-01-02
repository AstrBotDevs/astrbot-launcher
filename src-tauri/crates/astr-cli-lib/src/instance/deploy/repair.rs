//! Instance repair: redeploy Core and venv while selectively preserving user data.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::AppManifest;
use crate::context::AppContext;
use crate::download::ensure_version_archive;
use crate::error::{AppError, Result};
use crate::fsutil::{StagingDirGuard, copy_path, remove_dir_all_if_exists};
use crate::instance::cleanup::clear_pycache_recursive;
use crate::instance::crud::preserve_relative_paths;
use crate::instance::types::RepairPreserveScope;
use crate::paths::Paths;
use crate::progress::EventSink;

use super::webui::ensure_webui_for_version_after_restore;
use super::{deploy_instance_core_with_version, emit_progress};

pub async fn repair_instance(
    ctx: &AppContext,
    instance_id: &str,
    preserve_scope: RepairPreserveScope,
    sink: &dyn EventSink,
) -> Result<()> {
    crate::config::validate_instance_id(instance_id)?;
    let paths = &ctx.paths;

    let manifest = AppManifest::load(paths)?;
    let version = manifest
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?
        .version
        .clone();
    ensure_version_archive(&ctx.client, paths, &ctx.config, &version, Some(sink)).await?;

    crate::component::ensure_components_for_version(
        &ctx.client,
        paths,
        &ctx.config,
        &version,
        Some(sink),
    )
    .await?;
    emit_progress(sink, instance_id, "extract", "Preparing instance repair...");

    let core_dir = paths.instance_core_dir(instance_id);
    let venv_dir = paths.instance_venv_dir(instance_id);
    clear_stale_preserve_dirs(paths, instance_id);
    let preserved = preserve_selected_data(paths, instance_id, &core_dir, preserve_scope)?;

    if venv_dir.exists() {
        fs::remove_dir_all(&venv_dir).map_err(|e| {
            AppError::io(format!(
                "Failed to remove venv directory {:?}: {}",
                venv_dir, e
            ))
        })?;
    }

    match preserve_scope {
        RepairPreserveScope::DataDirectory => {
            fs::create_dir_all(&core_dir)
                .map_err(|e| AppError::io(format!("Failed to create core dir: {e}")))?;
            clear_core_except_data(&core_dir)?;
        }
        _ => {
            remove_dir_all_if_exists(&core_dir)?;
        }
    }

    deploy_instance_core_with_version(ctx, instance_id, &version, sink).await?;

    if let Some((preserved, _guard)) = preserved {
        emit_progress(sink, instance_id, "restore", "Restoring preserved data...");
        restore_preserved_data(&core_dir, &preserved)?;
        emit_progress(sink, instance_id, "restore", "Preserved data restored");
    }

    ensure_webui_for_version_after_restore(ctx, instance_id, &version, sink).await?;
    clear_pycache_in_dirs(&core_dir, &venv_dir)?;
    emit_progress(sink, instance_id, "done", "Instance repair complete");

    Ok(())
}

pub(crate) fn clear_core_except_data(core_dir: &Path) -> Result<()> {
    if !core_dir.exists() {
        return Ok(());
    }

    let entries = fs::read_dir(core_dir).map_err(|e| {
        AppError::io(format!(
            "Failed to read core directory {:?}: {}",
            core_dir, e
        ))
    })?;

    for entry in entries {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        if entry.file_name() == "data" {
            continue;
        }

        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| AppError::io(e.to_string()))?;

        if file_type.is_dir() {
            fs::remove_dir_all(&path).map_err(|e| {
                AppError::io(format!("Failed to clear directory {:?}: {}", path, e))
            })?;
        } else {
            fs::remove_file(&path)
                .map_err(|e| AppError::io(format!("Failed to clear file {:?}: {}", path, e)))?;
        }
    }

    Ok(())
}

struct PreservedData {
    items: Vec<PreservedItem>,
}

struct PreservedItem {
    relative_path: PathBuf,
    temp_path: PathBuf,
}

fn preserve_selected_data(
    paths: &Paths,
    instance_id: &str,
    core_dir: &Path,
    preserve_scope: RepairPreserveScope,
) -> Result<Option<(PreservedData, StagingDirGuard)>> {
    if matches!(preserve_scope, RepairPreserveScope::DataDirectory) {
        return Ok(None);
    }

    let data_dir = core_dir.join("data");
    if !data_dir.exists() {
        return Ok(None);
    }

    let temp_dir = paths
        .instance_dir(instance_id)
        .join(format!(".repair-preserve-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp_dir).map_err(|e| {
        AppError::io(format!(
            "Failed to create repair preserve directory {:?}: {}",
            temp_dir, e
        ))
    })?;
    let guard = StagingDirGuard::new(temp_dir.clone());

    let mut items = Vec::new();
    for relative_path in preserve_relative_paths(preserve_scope) {
        let source = data_dir.join(&relative_path);
        if !source.exists() {
            continue;
        }

        let temp_path = temp_dir.join(&relative_path);
        copy_path(&source, &temp_path)?;
        items.push(PreservedItem {
            relative_path,
            temp_path,
        });
    }

    Ok(Some((PreservedData { items }, guard)))
}

fn restore_preserved_data(core_dir: &Path, preserved: &PreservedData) -> Result<()> {
    let data_dir = core_dir.join("data");
    fs::create_dir_all(&data_dir)
        .map_err(|e| AppError::io(format!("Failed to create data dir: {e}")))?;

    for item in &preserved.items {
        copy_path(&item.temp_path, &data_dir.join(&item.relative_path))?;
    }

    Ok(())
}

fn clear_stale_preserve_dirs(paths: &Paths, instance_id: &str) {
    let instance_dir = paths.instance_dir(instance_id);
    let entries = match fs::read_dir(&instance_dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    "Failed to read instance directory {:?} before repair: {}",
                    instance_dir,
                    e
                );
            }
            return;
        }
    };

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.starts_with(".repair-preserve-") {
            let _ = remove_dir_all_if_exists(&entry.path());
        }
    }
}

fn clear_pycache_in_dirs(core_dir: &Path, venv_dir: &Path) -> Result<()> {
    if core_dir.exists() {
        clear_pycache_recursive(core_dir)?;
    }
    if venv_dir.exists() {
        clear_pycache_recursive(venv_dir)?;
    }
    Ok(())
}
