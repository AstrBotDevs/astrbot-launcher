//! Instance deployment functionality.

use std::fs;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter as _};

use super::types::DeployProgress;
use crate::archive::extract_zip_flat;
use crate::component;
use crate::config::{load_config, load_manifest, with_config_mut};
use crate::download::download_file;
use crate::error::{AppError, Result};
use crate::network_config;
use crate::utils::paths::{get_instance_core_dir, get_instance_venv_dir, get_venv_python};
use crate::utils::validation::validate_instance_id;
use crate::validation::resolve_version_zip_path;

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairPreserveScope {
    DataDirectory,
    ConfigAndDataFiles,
    CoreConfigAndDataFiles,
    DatabaseOnly,
}

/// Emit deployment progress event.
pub fn emit_progress(
    app_handle: &AppHandle,
    instance_id: &str,
    step: &str,
    message: &str,
    progress: u8,
) {
    let _ = app_handle.emit(
        "deploy-progress",
        DeployProgress {
            instance_id: instance_id.to_string(),
            step: step.to_string(),
            message: message.to_string(),
            progress,
        },
    );
}

/// Deploy an instance by extracting the version zip and setting up venv.
pub async fn deploy_instance(instance_id: &str, app_handle: &AppHandle) -> Result<()> {
    let manifest = load_manifest()?;
    let version = manifest
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?
        .version
        .clone();
    deploy_instance_with_version(instance_id, &version, app_handle).await
}

/// Deploy an instance using the provided target version.
pub async fn deploy_instance_with_version(
    instance_id: &str,
    version: &str,
    app_handle: &AppHandle,
) -> Result<()> {
    deploy_instance_with_version_impl(instance_id, version, app_handle, true).await
}

pub async fn deploy_instance_core_with_version(
    instance_id: &str,
    version: &str,
    app_handle: &AppHandle,
) -> Result<()> {
    deploy_instance_with_version_impl(instance_id, version, app_handle, false).await
}

async fn deploy_instance_with_version_impl(
    instance_id: &str,
    version: &str,
    app_handle: &AppHandle,
    ensure_webui: bool,
) -> Result<()> {
    validate_instance_id(instance_id)?;
    log::debug!(
        "Deploying instance {} with version {}",
        instance_id,
        version
    );

    let manifest = load_manifest()?;
    if !manifest
        .installed_versions
        .iter()
        .any(|v| v.version == version)
    {
        return Err(AppError::version_not_found(version));
    }
    let python = component::get_python_for_version(version)?;

    let zip_path = resolve_version_zip_path(version)?;
    if !zip_path.exists() {
        log::error!("Version zip not found: {:?}", zip_path);
        return Err(AppError::io(format!(
            "Version zip file not found: {:?}",
            zip_path
        )));
    }

    let core_dir = get_instance_core_dir(instance_id);
    let venv_dir = get_instance_venv_dir(instance_id);

    let main_py = core_dir.join("main.py");
    if !main_py.exists() {
        emit_progress(app_handle, instance_id, "extract", "正在解压代码...", 10);

        fs::create_dir_all(&core_dir)
            .map_err(|e| AppError::io(format!("Failed to create core dir: {}", e)))?;
        clear_core_except_data(&core_dir)?;

        extract_zip_flat(&zip_path, &core_dir)?;
        emit_progress(app_handle, instance_id, "extract", "代码解压完成", 30);
    }

    let venv_python = get_venv_python(&venv_dir);
    if !venv_python.exists() || is_venv_stale(&venv_dir, &python) {
        if venv_dir.exists() {
            log::warn!(
                "Instance {} venv is invalid or points to a stale Python home, recreating {:?}",
                instance_id,
                venv_dir
            );
            fs::remove_dir_all(&venv_dir).map_err(|e| {
                AppError::io(format!("Failed to remove stale venv {:?}: {}", venv_dir, e))
            })?;
        }
        emit_progress(app_handle, instance_id, "venv", "正在创建虚拟环境...", 40);
        component::create_venv(&venv_dir, &python).await?;
        emit_progress(app_handle, instance_id, "venv", "虚拟环境创建完成", 50);
    }

    emit_progress(app_handle, instance_id, "deps", "正在安装依赖...", 60);
    sync_dependencies(instance_id, &venv_python, &core_dir).await?;
    emit_progress(app_handle, instance_id, "deps", "依赖安装完成", 90);
    if ensure_webui {
        ensure_webui_for_version(instance_id, version, app_handle).await?;
    }

    // Note: "done" is emitted by start_instance after the instance is truly running.
    Ok(())
}

pub async fn repair_instance(
    instance_id: &str,
    preserve_scope: RepairPreserveScope,
    app_handle: &AppHandle,
) -> Result<()> {
    validate_instance_id(instance_id)?;

    let manifest = load_manifest()?;
    let version = manifest
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?
        .version
        .clone();
    if !manifest
        .installed_versions
        .iter()
        .any(|v| v.version == version)
    {
        return Err(AppError::version_not_found(&version));
    }
    let zip_path = resolve_version_zip_path(&version)?;
    if !zip_path.exists() {
        return Err(AppError::io(format!(
            "Version zip file not found: {:?}",
            zip_path
        )));
    }

    component::get_python_for_version(&version)?;
    emit_progress(app_handle, instance_id, "extract", "正在准备修复实例...", 5);

    let core_dir = get_instance_core_dir(instance_id);
    let venv_dir = get_instance_venv_dir(instance_id);
    clear_stale_preserve_dirs(instance_id);
    let preserved = preserve_selected_data(instance_id, &core_dir, preserve_scope)?;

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
                .map_err(|e| AppError::io(format!("Failed to create core dir: {}", e)))?;
            clear_core_except_data(&core_dir)?;
        }
        _ => {
            if core_dir.exists() {
                fs::remove_dir_all(&core_dir).map_err(|e| {
                    AppError::io(format!(
                        "Failed to remove core directory {:?}: {}",
                        core_dir, e
                    ))
                })?;
            }
        }
    }

    deploy_instance_core_with_version(instance_id, &version, app_handle).await?;

    if let Some(preserved) = preserved {
        emit_progress(
            app_handle,
            instance_id,
            "restore",
            "正在恢复保留数据...",
            92,
        );
        restore_preserved_data(&core_dir, &preserved)?;
        remove_preserve_dir(&preserved.temp_dir);
        emit_progress(app_handle, instance_id, "restore", "保留数据恢复完成", 95);
    }

    ensure_webui_for_version_after_restore(instance_id, &version, app_handle).await?;
    clear_pycache_in_dirs(&core_dir, &venv_dir)?;
    emit_progress(app_handle, instance_id, "done", "实例修复完成", 100);

    Ok(())
}

fn clear_core_except_data(core_dir: &Path) -> Result<()> {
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
    temp_dir: PathBuf,
    items: Vec<PreservedItem>,
}

struct PreservedItem {
    relative_path: PathBuf,
    temp_path: PathBuf,
}

fn preserve_selected_data(
    instance_id: &str,
    core_dir: &Path,
    preserve_scope: RepairPreserveScope,
) -> Result<Option<PreservedData>> {
    if matches!(preserve_scope, RepairPreserveScope::DataDirectory) {
        return Ok(None);
    }

    let data_dir = core_dir.join("data");
    if !data_dir.exists() {
        return Ok(None);
    }

    let temp_dir = crate::utils::paths::get_instance_dir(instance_id)
        .join(format!(".repair-preserve-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp_dir).map_err(|e| {
        AppError::io(format!(
            "Failed to create repair preserve directory {:?}: {}",
            temp_dir, e
        ))
    })?;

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

    Ok(Some(PreservedData { temp_dir, items }))
}

fn preserve_relative_paths(preserve_scope: RepairPreserveScope) -> Vec<PathBuf> {
    match preserve_scope {
        RepairPreserveScope::DataDirectory => Vec::new(),
        RepairPreserveScope::ConfigAndDataFiles => vec![
            PathBuf::from("config"),
            PathBuf::from("data_v4.db"),
            PathBuf::from("cmd_config.json"),
            PathBuf::from("mcp_server.json"),
        ],
        RepairPreserveScope::CoreConfigAndDataFiles => vec![
            PathBuf::from("data_v4.db"),
            PathBuf::from("cmd_config.json"),
            PathBuf::from("mcp_server.json"),
        ],
        RepairPreserveScope::DatabaseOnly => vec![PathBuf::from("data_v4.db")],
    }
}

fn copy_path(source: &Path, target: &Path) -> Result<()> {
    let metadata = fs::metadata(source)
        .map_err(|e| AppError::io(format!("Failed to read metadata {:?}: {}", source, e)))?;

    if metadata.is_dir() {
        copy_dir_recursive(source, target)?;
    } else {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                AppError::io(format!("Failed to create directory {:?}: {}", parent, e))
            })?;
        }
        fs::copy(source, target).map_err(|e| {
            AppError::io(format!(
                "Failed to copy {:?} to {:?}: {}",
                source, target, e
            ))
        })?;
    }

    Ok(())
}

fn copy_dir_recursive(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)
        .map_err(|e| AppError::io(format!("Failed to create directory {:?}: {}", target, e)))?;

    for entry in fs::read_dir(source)
        .map_err(|e| AppError::io(format!("Failed to read directory {:?}: {}", source, e)))?
    {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        let file_type = entry.file_type().map_err(|e| AppError::io(e.to_string()))?;

        if file_type.is_dir() {
            copy_dir_recursive(&source_path, &target_path)?;
        } else if file_type.is_file() {
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    AppError::io(format!("Failed to create directory {:?}: {}", parent, e))
                })?;
            }
            fs::copy(&source_path, &target_path).map_err(|e| {
                AppError::io(format!(
                    "Failed to copy {:?} to {:?}: {}",
                    source_path, target_path, e
                ))
            })?;
        }
    }

    Ok(())
}

fn restore_preserved_data(core_dir: &Path, preserved: &PreservedData) -> Result<()> {
    let data_dir = core_dir.join("data");
    fs::create_dir_all(&data_dir)
        .map_err(|e| AppError::io(format!("Failed to create data dir: {}", e)))?;

    for item in &preserved.items {
        copy_path(&item.temp_path, &data_dir.join(&item.relative_path))?;
    }

    Ok(())
}

fn remove_preserve_dir(temp_dir: &Path) {
    if let Err(e) = fs::remove_dir_all(temp_dir) {
        log::warn!(
            "Failed to remove repair preserve directory {:?}: {}",
            temp_dir,
            e
        );
    }
}

fn clear_stale_preserve_dirs(instance_id: &str) {
    let instance_dir = crate::utils::paths::get_instance_dir(instance_id);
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

    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if !file_name.starts_with(".repair-preserve-") {
            continue;
        }

        remove_preserve_dir(&entry.path());
    }
}

fn remove_dashboard_temp_dir(temp_dir: &Path) {
    if let Err(e) = fs::remove_dir_all(temp_dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!(
                "Failed to remove stale dashboard temporary directory {:?}: {}",
                temp_dir,
                e
            );
        }
    }
}

fn clear_stale_dashboard_temp_dirs(data_dir: &Path) {
    let entries = match fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    "Failed to read data directory {:?} before WebUI update: {}",
                    data_dir,
                    e
                );
            }
            return;
        }
    };

    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if !file_name.starts_with(".dashboard-dist-") {
            continue;
        }

        remove_dashboard_temp_dir(&entry.path());
    }
}

fn clear_pycache_in_dirs(core_dir: &Path, venv_dir: &Path) -> Result<()> {
    if core_dir.exists() {
        super::cleanup::clear_pycache_recursive(core_dir)?;
    }
    if venv_dir.exists() {
        super::cleanup::clear_pycache_recursive(venv_dir)?;
    }

    Ok(())
}

async fn sync_dependencies(instance_id: &str, venv_python: &Path, core_path: &Path) -> Result<()> {
    let config = load_config()?;
    let use_uv = config.use_uv_for_deps;

    if use_uv {
        if component::is_uv_installed() {
            let venv_dir = get_instance_venv_dir(instance_id);
            return component::uv_sync(venv_python, &venv_dir, core_path, &config).await;
        }

        // uv component disappeared unexpectedly: auto-disable and fall back to pip.
        if let Err(e) = with_config_mut(|cfg| {
            cfg.use_uv_for_deps = false;
            Ok(())
        }) {
            log::warn!("Failed to persist uv fallback to pip: {}", e);
        }
    }

    let requirements_path = core_path.join("requirements.txt");
    if !requirements_path.exists() {
        return Ok(());
    }

    component::pip_install_requirements(venv_python, core_path, &config).await?;

    Ok(())
}

pub async fn ensure_webui_for_version(
    instance_id: &str,
    version: &str,
    app_handle: &AppHandle,
) -> Result<()> {
    ensure_webui_for_version_with_progress(instance_id, version, app_handle, (91, 93, 94)).await
}

pub async fn ensure_webui_for_version_after_restore(
    instance_id: &str,
    version: &str,
    app_handle: &AppHandle,
) -> Result<()> {
    ensure_webui_for_version_with_progress(instance_id, version, app_handle, (96, 97, 98)).await
}

async fn ensure_webui_for_version_with_progress(
    instance_id: &str,
    version: &str,
    app_handle: &AppHandle,
    progress: (u8, u8, u8),
) -> Result<()> {
    validate_instance_id(instance_id)?;

    let core_dir = get_instance_core_dir(instance_id);
    let data_dir = core_dir.join("data");
    let dist_dir = data_dir.join("dist");
    clear_stale_dashboard_temp_dirs(&data_dir);
    let version_file = webui_version_file(&dist_dir);
    if read_trimmed(&version_file)
        .as_deref()
        .is_some_and(|installed| versions_match(installed, version))
    {
        return Ok(());
    }

    emit_progress(
        app_handle,
        instance_id,
        "webui",
        "正在下载 WebUI...",
        progress.0,
    );

    fs::create_dir_all(&data_dir)
        .map_err(|e| AppError::io(format!("Failed to create data dir: {}", e)))?;
    let config = load_config()?;
    let client = network_config::build_http_client_from_config(config.as_ref())?;
    let urls = network_config::astrbot_dashboard_archive_urls(config.as_ref(), version);
    let zip_path = data_dir.join("dashboard.zip");
    let temp_dist_dir = data_dir.join(format!(".dashboard-dist-{}", uuid::Uuid::new_v4()));
    let mut last_error: Option<AppError> = None;
    let mut install_result: Result<()> = Err(AppError::network("No usable WebUI download URL"));

    for (index, url) in urls.iter().enumerate() {
        if index > 0 {
            log::warn!("Retrying WebUI download with fallback URL: {}", url);
        }

        let _ = fs::remove_file(&zip_path);
        clear_dir_if_exists(&temp_dist_dir)?;

        if let Err(error) = download_file(&client, url, &zip_path, None).await {
            log::warn!("WebUI download failed for {}: {}", url, error);
            last_error = Some(AppError::network(format!(
                "Failed to download WebUI from {}: {}",
                url, error
            )));
            continue;
        }

        emit_progress(
            app_handle,
            instance_id,
            "webui",
            "正在解压 WebUI...",
            progress.1,
        );

        match extract_webui_archive(&zip_path, &temp_dist_dir, version) {
            Ok(()) => {
                let replace_result = replace_webui_dist(&dist_dir, &temp_dist_dir);
                if let Err(error) = replace_result {
                    last_error = Some(error);
                    break;
                }
                let _ = fs::remove_file(&zip_path);
                emit_progress(
                    app_handle,
                    instance_id,
                    "webui",
                    "WebUI 替换完成",
                    progress.2,
                );
                install_result = Ok(());
                break;
            }
            Err(error) => {
                log::warn!("WebUI archive from {} is not usable: {}", url, error);
                last_error = Some(error);
            }
        }
    }

    let _ = fs::remove_file(&zip_path);
    clear_dir_if_exists(&temp_dist_dir)?;

    if install_result.is_ok() {
        return install_result;
    }

    Err(last_error.unwrap_or_else(|| AppError::network("No usable WebUI download URL")))
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|content| content.trim().to_string())
        .filter(|content| !content.is_empty())
}

fn extract_webui_archive(zip_path: &Path, temp_dist_dir: &Path, version: &str) -> Result<()> {
    extract_zip_flat(zip_path, temp_dist_dir)
        .map_err(|e| AppError::io(format!("Failed to extract WebUI: {}", e)))?;

    let installed_version = read_trimmed(&webui_version_file(temp_dist_dir)).ok_or_else(|| {
        AppError::io(format!(
            "Downloaded WebUI archive does not contain {:?}",
            webui_version_file(temp_dist_dir)
        ))
    })?;

    if !versions_match(&installed_version, version) {
        return Err(AppError::io(format!(
            "Downloaded WebUI version {} does not match target version {}",
            installed_version, version
        )));
    }

    Ok(())
}

fn replace_webui_dist(dist_dir: &Path, temp_dist_dir: &Path) -> Result<()> {
    let parent = dist_dir.parent().ok_or_else(|| {
        AppError::io(format!(
            "Failed to resolve parent directory for WebUI dist {:?}",
            dist_dir
        ))
    })?;
    let backup_dist_dir = parent.join(format!(".dashboard-dist-backup-{}", uuid::Uuid::new_v4()));

    let backup_created = if dist_dir.exists() {
        fs::rename(dist_dir, &backup_dist_dir).map_err(|e| {
            AppError::io(format!(
                "Failed to move existing WebUI directory {:?} to backup {:?}: {}",
                dist_dir, backup_dist_dir, e
            ))
        })?;
        true
    } else {
        false
    };

    match fs::rename(temp_dist_dir, dist_dir) {
        Ok(()) => {
            if backup_created {
                clear_dir_if_exists(&backup_dist_dir)?;
            }
            Ok(())
        }
        Err(replace_error) => {
            if backup_created {
                if dist_dir.exists() {
                    let _ = clear_dir_if_exists(dist_dir);
                }
                if let Err(rollback_error) = fs::rename(&backup_dist_dir, dist_dir) {
                    return Err(AppError::io(format!(
                        "Failed to replace WebUI {:?} with {:?}: {}. Rollback from {:?} also failed: {}",
                        dist_dir, temp_dist_dir, replace_error, backup_dist_dir, rollback_error
                    )));
                }
            }

            Err(AppError::io(format!(
                "Failed to replace WebUI directory {:?} with {:?}: {}",
                dist_dir, temp_dist_dir, replace_error
            )))
        }
    }
}

fn clear_dir_if_exists(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::io(format!(
            "Failed to remove directory {:?}: {}",
            path, e
        ))),
    }
}

fn webui_version_file(dist_dir: &Path) -> PathBuf {
    dist_dir.join("assets").join("version")
}

fn is_venv_stale(venv_dir: &Path, python: &Path) -> bool {
    let Ok(cfg) = fs::read_to_string(venv_dir.join("pyvenv.cfg")) else {
        return true;
    };
    let Some(home) = cfg.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "home").then_some(value.trim())
    }) else {
        return true;
    };
    let home_path = Path::new(home);
    if !home_path.is_dir() {
        return true;
    }

    let expected_raw = python.parent();
    let expected_canonical = fs::canonicalize(python)
        .ok()
        .and_then(|resolved| resolved.parent().map(Path::to_path_buf));
    let home_canonical = fs::canonicalize(home_path).ok();

    let matches_dir = |expected: &Path| {
        home_path == expected
            || match (&home_canonical, fs::canonicalize(expected).ok()) {
                (Some(a), Some(b)) => a == &b,
                _ => false,
            }
    };

    !(expected_raw.is_some_and(matches_dir)
        || expected_canonical.as_deref().is_some_and(matches_dir))
}

fn versions_match(installed: &str, target: &str) -> bool {
    installed.trim().eq_ignore_ascii_case(target.trim())
        || installed
            .trim()
            .trim_start_matches(['v', 'V'])
            .eq_ignore_ascii_case(target.trim().trim_start_matches(['v', 'V']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn venv_stale_detection_handles_matching_missing_and_relocated_homes() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("astrbot-venv-test-{}", uuid::Uuid::new_v4()));
        let python_dir = root.join("new_python");
        let old_python_dir = root.join("old_python");
        let venv_dir = root.join("venv");
        fs::create_dir_all(&python_dir)?;
        fs::create_dir_all(&old_python_dir)?;
        fs::create_dir_all(&venv_dir)?;

        let python_exe = python_dir.join("python");
        fs::write(&python_exe, b"")?;

        // Missing pyvenv.cfg -> stale
        assert!(is_venv_stale(&venv_dir, &python_exe));

        // Matching home -> healthy
        fs::write(
            venv_dir.join("pyvenv.cfg"),
            format!("home = {}\n", python_dir.display()),
        )?;
        assert!(!is_venv_stale(&venv_dir, &python_exe));

        // Relocated to another existing dir -> stale
        fs::write(
            venv_dir.join("pyvenv.cfg"),
            format!("home = {}\n", old_python_dir.display()),
        )?;
        assert!(is_venv_stale(&venv_dir, &python_exe));

        // Deleted old dir -> stale
        fs::remove_dir_all(&old_python_dir)?;
        assert!(is_venv_stale(&venv_dir, &python_exe));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
