//! Instance deployment pipeline: ensure runtimes → extract Core → create venv →
//! sync dependencies (uv) → prepare matching WebUI assets.

mod repair;
mod webui;

use std::fs;
use std::path::Path;

use crate::archive::extract_zip_flat;
use crate::component;
use crate::config::{AppManifest, validate_instance_id};
use crate::context::AppContext;
use crate::download::{ensure_version_archive, redownload_version_archive};
use crate::error::{AppError, Result};
use crate::paths::get_venv_python;
use crate::progress::{EventSink, ProgressEvent};

pub use repair::repair_instance;
pub use webui::{ensure_webui_for_version, ensure_webui_for_version_after_restore};

pub fn emit_progress(sink: &dyn EventSink, instance_id: &str, step: &str, message: &str) {
    sink.emit(ProgressEvent {
        kind: "deploy".to_string(),
        id: instance_id.to_string(),
        step: step.to_string(),
        message: message.to_string(),
        progress: None,
        downloaded: None,
        total: None,
    });
}

/// Deploy an instance using its configured version (self-healing preflight).
pub async fn deploy_instance(
    ctx: &AppContext,
    instance_id: &str,
    sink: &dyn EventSink,
) -> Result<()> {
    let manifest = AppManifest::load(&ctx.paths)?;
    let version = manifest
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?
        .version
        .clone();
    deploy_instance_with_version(ctx, instance_id, &version, sink).await
}

pub async fn deploy_instance_with_version(
    ctx: &AppContext,
    instance_id: &str,
    version: &str,
    sink: &dyn EventSink,
) -> Result<()> {
    deploy_instance_with_version_impl(ctx, instance_id, version, sink, true).await
}

pub async fn deploy_instance_core_with_version(
    ctx: &AppContext,
    instance_id: &str,
    version: &str,
    sink: &dyn EventSink,
) -> Result<()> {
    deploy_instance_with_version_impl(ctx, instance_id, version, sink, false).await
}

async fn deploy_instance_with_version_impl(
    ctx: &AppContext,
    instance_id: &str,
    version: &str,
    sink: &dyn EventSink,
    ensure_webui: bool,
) -> Result<()> {
    validate_instance_id(instance_id)?;
    log::debug!(
        "Deploying instance {} with version {}",
        instance_id,
        version
    );

    let paths = &ctx.paths;
    component::ensure_components_for_version(&ctx.client, paths, &ctx.config, version, Some(sink))
        .await?;
    let (python_runtime, _) = component::get_python_for_version(paths, version)?;

    // Download the version archive on demand if missing or corrupted;
    // otherwise reuse the verified local zip.
    let zip_path =
        ensure_version_archive(&ctx.client, paths, &ctx.config, version, Some(sink)).await?;

    let core_dir = paths.instance_core_dir(instance_id);
    let venv_dir = paths.instance_venv_dir(instance_id);

    let main_py = core_dir.join("main.py");
    if !main_py.exists() {
        emit_progress(sink, instance_id, "extract", "Extracting core code...");

        fs::create_dir_all(&core_dir)
            .map_err(|e| AppError::io(format!("Failed to create core dir: {e}")))?;
        repair::clear_core_except_data(&core_dir)?;

        if let Err(first_err) = extract_zip_flat(&zip_path, &core_dir, Some(sink)) {
            log::warn!(
                "Failed to extract version {} archive {}: {}; re-downloading...",
                version,
                zip_path.display(),
                first_err
            );
            emit_progress(
                sink,
                instance_id,
                "extract",
                "Archive extraction failed; re-downloading...",
            );
            let fresh_zip =
                redownload_version_archive(&ctx.client, paths, &ctx.config, version, Some(sink))
                    .await?;
            repair::clear_core_except_data(&core_dir)?;
            extract_zip_flat(&fresh_zip, &core_dir, Some(sink))?;
        }
        emit_progress(sink, instance_id, "extract", "Core extraction complete");
    }

    let venv_python = get_venv_python(&venv_dir);
    if !venv_python.exists() {
        // Stage messages come from `create_venv` itself; emitting them here
        // too would print the same line twice.
        component::create_venv(
            paths,
            &ctx.config,
            python_runtime,
            &venv_dir,
            Some(sink),
            instance_id,
        )
        .await?;
    }

    emit_progress(sink, instance_id, "deps", "Installing dependencies...");
    sync_dependencies(ctx, instance_id, &core_dir, sink).await?;
    emit_progress(sink, instance_id, "deps", "Dependencies installed");
    if ensure_webui {
        ensure_webui_for_version(ctx, instance_id, version, sink).await?;
    }

    Ok(())
}

async fn sync_dependencies(
    ctx: &AppContext,
    instance_id: &str,
    core_path: &Path,
    sink: &dyn EventSink,
) -> Result<()> {
    let paths = &ctx.paths;
    component::ensure_component_installed(
        &ctx.client,
        paths,
        &ctx.config,
        component::ComponentId::UV,
        Some(sink),
    )
    .await?;

    let venv_dir = paths.instance_venv_dir(instance_id);
    if core_path.join("pyproject.toml").exists() {
        component::uv_sync(
            paths,
            &ctx.config,
            &venv_dir,
            core_path,
            Some(sink),
            instance_id,
        )
        .await
    } else if core_path.join("requirements.txt").exists() {
        component::uv_pip_install_requirements(
            paths,
            &ctx.config,
            &venv_dir,
            core_path,
            Some(sink),
            instance_id,
        )
        .await
    } else {
        log::debug!(
            "No dependency manifest in {:?}; skipping dependency installation",
            core_path
        );
        Ok(())
    }
}
