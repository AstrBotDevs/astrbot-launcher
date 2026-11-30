//! Instance CRUD operations.

use tauri::AppHandle;

use super::deploy::{
    deploy_instance_core_with_version, emit_progress, ensure_webui_for_version_after_restore,
};
use super::types::{CmdConfig, InstanceStatus};
use crate::backup::{create_backup, find_pending_auto_backup, restore_data_to_instance};
use crate::component::get_python_for_version;
use crate::config::{
    load_manifest, with_manifest_mut, AppManifest, InstanceConfig, DEFAULT_INSTANCE_HOST,
};
use crate::error::{AppError, Result};
use crate::process::{InstanceRuntimeInfo, InstanceState, ProcessManager};
use crate::utils::paths::{get_instance_core_dir, get_instance_dir, get_instance_venv_dir};
use crate::utils::validation::{validate_instance_id, INSTANCE_ID_ALPHABET, INSTANCE_ID_LENGTH};

fn ensure_version_installed(manifest: &AppManifest, version: &str) -> Result<()> {
    if manifest
        .installed_versions
        .iter()
        .any(|installed| installed.version == version)
    {
        Ok(())
    } else {
        Err(AppError::version_not_found(version))
    }
}

fn update_instance_config(
    instance_id: &str,
    name: Option<&str>,
    version: Option<&str>,
    host: Option<&str>,
    port: Option<u16>,
    check_update_enabled: Option<bool>,
) -> Result<()> {
    let id = instance_id.to_string();
    let name_owned = name.map(ToOwned::to_owned);
    let version_owned = version.map(ToOwned::to_owned);
    let host_owned = host.map(normalize_instance_host);

    with_manifest_mut(move |manifest| {
        let instance = manifest
            .instances
            .get_mut(&id)
            .ok_or_else(|| AppError::instance_not_found(&id))?;

        if let Some(ref n) = name_owned {
            instance.name = n.clone();
        }
        if let Some(ref v) = version_owned {
            instance.version = v.clone();
        }
        if let Some(ref h) = host_owned {
            instance.host = h.clone();
        }
        if let Some(p) = port {
            instance.port = p;
        }
        if let Some(c) = check_update_enabled {
            instance.check_update_enabled = c;
        }
        Ok(())
    })
}

pub(super) fn normalize_instance_host(host: &str) -> String {
    let host = host.trim();
    if host.is_empty() {
        DEFAULT_INSTANCE_HOST.to_string()
    } else {
        host.to_string()
    }
}

pub(super) fn is_dashboard_enabled(instance_id: &str) -> bool {
    if validate_instance_id(instance_id).is_err() {
        return false;
    }

    let core_dir = get_instance_core_dir(instance_id);
    let config_path = core_dir.join("data").join("cmd_config.json");

    if !config_path.exists() {
        return true;
    }

    match std::fs::read_to_string(&config_path) {
        Ok(content) => {
            let content = content.trim_start_matches('\u{feff}');
            match serde_json::from_str::<CmdConfig>(content) {
                Ok(config) => matches!(
                    config.dashboard.and_then(|dashboard| dashboard.enable),
                    Some(true)
                ),
                Err(e) => {
                    log::warn!(
                        "Failed to parse cmd_config.json for instance {}: {}, defaulting dashboard to disabled",
                        instance_id, e
                    );
                    false
                }
            }
        }
        Err(e) => {
            log::warn!(
                "Failed to read cmd_config.json for instance {}: {}, defaulting dashboard to disabled",
                instance_id, e
            );
            false
        }
    }
}

/// Create a new instance.
pub fn create_instance(name: &str, version: &str, port: u16) -> Result<()> {
    log::info!("Creating instance '{}' with version {}", name, version);
    let manifest = load_manifest()?;
    ensure_version_installed(&manifest, version)?;

    let use_short_instance_id = crate::config::load_config()?.use_short_instance_id;
    let name = name.to_string();
    let version = version.to_string();
    with_manifest_mut(move |manifest| {
        ensure_version_installed(manifest, &version)?;

        let instances_dir = crate::utils::paths::get_data_dir().join("instances");
        std::fs::create_dir_all(&instances_dir)
            .map_err(|e| AppError::io(format!("Failed to create instances dir: {}", e)))?;
        // Check both manifest entries and orphan directories. Exclusive creation
        // also prevents reusing an existing directory on Windows.
        let key = loop {
            let id = if use_short_instance_id {
                nanoid::nanoid!(INSTANCE_ID_LENGTH, &INSTANCE_ID_ALPHABET)
            } else {
                uuid::Uuid::new_v4().to_string()
            };
            if manifest.instances.contains_key(&id) {
                continue;
            }
            match std::fs::create_dir(instances_dir.join(&id)) {
                Ok(()) => break id,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(AppError::io(format!(
                        "Failed to create instance dir: {}",
                        e
                    )));
                }
            }
        };
        let instance = InstanceConfig {
            name,
            version,
            host: DEFAULT_INSTANCE_HOST.to_string(),
            port,
            created_at: chrono::Utc::now().to_rfc3339(),
            check_update_enabled: true,
        };

        manifest.instances.insert(key, instance);
        Ok(())
    })
}

/// Delete an instance. Caller must ensure the instance is not running
/// (e.g. by acquiring a guard).
pub fn delete_instance(instance_id: &str) -> Result<()> {
    validate_instance_id(instance_id)?;
    log::info!("Deleting instance {}", instance_id);

    with_manifest_mut(|manifest| {
        manifest
            .instances
            .remove(instance_id)
            .ok_or_else(|| AppError::instance_not_found(instance_id))?;
        Ok(())
    })?;

    let instance_dir = get_instance_dir(instance_id);
    if instance_dir.exists() {
        if let Err(e) = std::fs::remove_dir_all(&instance_dir) {
            log::warn!(
                "Failed to remove instance directory {:?}: {}",
                instance_dir,
                e
            );
        }
    }

    Ok(())
}

/// Update an instance's name, port, or version.
/// If version changes, performs the full upgrade/downgrade pipeline:
/// backup → clear → deploy → restore data → update config → cleanup → done.
/// Does NOT auto-start the instance.
pub async fn update_instance(
    instance_id: &str,
    name: Option<&str>,
    version: Option<&str>,
    host: Option<&str>,
    port: Option<u16>,
    check_update_enabled: Option<bool>,
    app_handle: &AppHandle,
) -> Result<()> {
    validate_instance_id(instance_id)?;

    // Determine whether this is a version change
    let new_version = {
        let manifest = load_manifest()?;
        let instance = manifest
            .instances
            .get(instance_id)
            .ok_or_else(|| AppError::instance_not_found(instance_id))?;
        if let Some(v) = version {
            if instance.version != v {
                ensure_version_installed(&manifest, v)?;
                Some(v.to_string())
            } else {
                None
            }
        } else {
            None
        }
    };

    let pending_auto_backup = if new_version.is_some() {
        find_pending_auto_backup(instance_id)?
    } else {
        None
    };
    if let Some(pending_auto_backup) = pending_auto_backup {
        return Err(AppError::backup(format!(
            "检测到未处理的自动备份 {}（{}）。这通常表示上次升降级的数据还原失败。请先在“备份管理”中手动恢复该备份并确认数据，再继续升降级。",
            pending_auto_backup.filename, pending_auto_backup.path
        )));
    }

    if let Some(ref new_version) = new_version {
        get_python_for_version(new_version)?;
        log::info!(
            "Updating instance {} to version {}",
            instance_id,
            new_version
        );
        // Version change

        let core_dir = get_instance_core_dir(instance_id);

        // Backup
        emit_progress(app_handle, instance_id, "backup", "正在备份数据...", 5);
        let backup_path = if core_dir.join("data").exists() {
            Some(create_backup(instance_id, true)?)
        } else {
            None
        };
        emit_progress(app_handle, instance_id, "backup", "数据备份完成", 10);

        // Clear core_dir and venv_dir
        if core_dir.exists() {
            std::fs::remove_dir_all(&core_dir).map_err(|e| {
                AppError::io(format!(
                    "Failed to remove core directory {:?}: {}",
                    core_dir, e
                ))
            })?;
        }
        let venv_dir = get_instance_venv_dir(instance_id);
        if venv_dir.exists() {
            std::fs::remove_dir_all(&venv_dir).map_err(|e| {
                AppError::io(format!(
                    "Failed to remove venv directory {:?}: {}",
                    venv_dir, e
                ))
            })?;
        }

        // Deploy(internally emits extract 10-30%, venv 40-50%, deps 60-90%)
        deploy_instance_core_with_version(instance_id, new_version, app_handle).await?;

        // Restore data from backup
        if let Some(ref bp) = backup_path {
            emit_progress(app_handle, instance_id, "restore", "正在还原数据...", 92);
            restore_data_to_instance(bp, instance_id).map_err(|err| {
                AppError::backup(format!(
                    "自动备份还原失败，已保留备份 {}。请在“备份管理”中手动恢复该备份并确认数据。原始错误: {}",
                    bp, err
                ))
            })?;
            emit_progress(app_handle, instance_id, "restore", "数据还原完成", 95);
        }

        ensure_webui_for_version_after_restore(instance_id, new_version, app_handle).await?;

        // Update config(version + optional name/port) after the operation completes successfully.
        // This prevents "config says new version" while the deployment hasn't fully finished.
        update_instance_config(
            instance_id,
            name,
            Some(new_version.as_str()),
            host,
            port,
            check_update_enabled,
        )?;

        emit_progress(app_handle, instance_id, "done", "更新完成", 100);
        Ok(())
    } else {
        // No version change
        update_instance_config(instance_id, name, version, host, port, check_update_enabled)
    }
}

/// List all instances with their running status.
pub fn list_instances(
    process_manager: &ProcessManager,
    manifest: &AppManifest,
) -> Vec<InstanceStatus> {
    let runtime_info = process_manager.get_runtime_info();

    let mut instances: Vec<InstanceStatus> = manifest
        .instances
        .iter()
        .map(|(id, inst)| {
            let (state, port, dashboard_enabled) = match runtime_info.get(id) {
                Some(InstanceRuntimeInfo::Starting) => {
                    (InstanceState::Starting, inst.port, is_dashboard_enabled(id))
                }
                Some(InstanceRuntimeInfo::Live {
                    port,
                    dashboard_enabled,
                }) => (InstanceState::Running, *port, *dashboard_enabled),
                Some(InstanceRuntimeInfo::Stopping {
                    port,
                    dashboard_enabled,
                }) => (InstanceState::Stopping, *port, *dashboard_enabled),
                None => (InstanceState::Stopped, inst.port, is_dashboard_enabled(id)),
            };

            let pid_tracker_not_available = !dashboard_enabled && std::env::consts::OS == "windows";

            InstanceStatus {
                id: id.clone(),
                name: inst.name.clone(),
                state,
                port,
                version: inst.version.clone(),
                dashboard_enabled,
                pid_tracker_not_available,
                configured_host: normalize_instance_host(&inst.host),
                configured_port: inst.port,
                check_update_enabled: inst.check_update_enabled,
            }
        })
        .collect();

    instances.sort_by_cached_key(|a| a.id.clone());
    instances
}
