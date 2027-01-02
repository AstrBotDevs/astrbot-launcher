//! Instance CRUD and version-change pipeline.

use std::fs;
use std::path::PathBuf;

use crate::backup::{create_backup, find_pending_auto_backup, restore_data_to_instance};
use crate::component;
use crate::config::{
    AppManifest, DEFAULT_INSTANCE_HOST, INSTANCE_ID_ALPHABET, INSTANCE_ID_LENGTH, InstanceConfig,
    validate_instance_id, validate_version_tag,
};
use crate::context::AppContext;
use crate::download::{CleanupWarning, ensure_version_archive};
use crate::error::{AppError, Result};
use crate::instance::deploy::{
    deploy_instance_core_with_version, emit_progress, ensure_webui_for_version_after_restore,
};
use crate::instance::types::{CmdConfig, RepairPreserveScope};
use crate::paths::{DEFAULT_INSTANCE_ID, Paths};
use crate::progress::EventSink;

/// The built-in instance id (`default`) is reserved: it is always present,
/// never manually created, never removed. Compare case-insensitively and
/// ignoring trailing dots/spaces — on Windows those variants resolve to the
/// same directory (the manifest lookup itself stays exact).
pub fn is_reserved_instance_id(id: &str) -> bool {
    id.trim_end_matches([' ', '.'])
        .eq_ignore_ascii_case(DEFAULT_INSTANCE_ID)
}

pub fn normalize_instance_host(host: &str) -> String {
    let host = host.trim();
    if host.is_empty() {
        DEFAULT_INSTANCE_HOST.to_string()
    } else {
        host.to_string()
    }
}

pub fn is_dashboard_enabled(paths: &Paths, instance_id: &str) -> bool {
    if validate_instance_id(instance_id).is_err() {
        return false;
    }

    let config_path = paths
        .instance_core_dir(instance_id)
        .join("data")
        .join("cmd_config.json");

    if !config_path.exists() {
        return true;
    }

    match fs::read_to_string(&config_path) {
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
                        instance_id,
                        e
                    );
                    false
                }
            }
        }
        Err(e) => {
            log::warn!(
                "Failed to read cmd_config.json for instance {}: {}, defaulting dashboard to disabled",
                instance_id,
                e
            );
            false
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreateInstanceOptions {
    pub id: Option<String>,
    pub name: String,
    pub version: String,
    pub host: String,
    pub port: u16,
}

/// Create a new instance. Callers ensure the version archive is present via
/// `ensure_version_archive`.
pub fn create_instance_with_id(paths: &Paths, options: CreateInstanceOptions) -> Result<String> {
    let CreateInstanceOptions {
        id,
        name,
        version,
        host,
        port,
    } = options;
    log::info!("Creating instance '{}' with version {}", name, version);
    validate_version_tag(&version)?;

    if let Some(requested) = id.as_deref()
        && is_reserved_instance_id(requested)
    {
        return Err(AppError::other(format!(
            "'{DEFAULT_INSTANCE_ID}' is the built-in instance id and cannot be created manually"
        )));
    }

    let use_short_instance_id = crate::config::AppConfig::load(paths)?.use_short_instance_id;
    let normalized_host = normalize_instance_host(&host);
    let fixed_id = id.map(|s| s.trim().to_string());

    AppManifest::update(paths, move |manifest| {
        let instances_dir = paths.instances_dir();
        fs::create_dir_all(&instances_dir)
            .map_err(|e| AppError::io(format!("Failed to create instances dir: {e}")))?;

        let key = if let Some(requested) = fixed_id {
            validate_instance_id(&requested)?;
            if manifest.instances.contains_key(&requested) {
                return Err(AppError::other(format!(
                    "Instance '{requested}' already exists"
                )));
            }
            match fs::create_dir(instances_dir.join(&requested)) {
                Ok(()) => requested,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(AppError::other(format!(
                        "Instance directory '{}' already exists on disk. Use 'astr instance rebuild' to adopt it or remove it first.",
                        instances_dir.join(&requested).display()
                    )));
                }
                Err(e) => {
                    return Err(AppError::io(format!("Failed to create instance dir: {e}")));
                }
            }
        } else {
            loop {
                let candidate = if use_short_instance_id {
                    nanoid::nanoid!(INSTANCE_ID_LENGTH, &INSTANCE_ID_ALPHABET)
                } else {
                    uuid::Uuid::new_v4().to_string()
                };
                if manifest.instances.contains_key(&candidate)
                    || is_reserved_instance_id(&candidate)
                {
                    continue;
                }
                match fs::create_dir(instances_dir.join(&candidate)) {
                    Ok(()) => break candidate,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        return Err(AppError::io(format!("Failed to create instance dir: {e}")));
                    }
                }
            }
        };

        let instance = InstanceConfig {
            name,
            version,
            host: normalized_host,
            port,
            check_update_enabled: true,
        };

        manifest.instances.insert(key.clone(), instance);
        Ok(key)
    })
}

/// Delete an instance. Caller must hold the per-instance exclusive lock and
/// ensure the instance is stopped. The built-in instance can never be deleted.
pub fn delete_instance(paths: &Paths, instance_id: &str) -> Result<Vec<CleanupWarning>> {
    validate_instance_id(instance_id)?;
    if is_reserved_instance_id(instance_id) {
        return Err(AppError::other(format!(
            "The built-in instance '{DEFAULT_INSTANCE_ID}' cannot be removed"
        )));
    }
    log::info!("Deleting instance {}", instance_id);

    AppManifest::update(paths, |manifest| {
        manifest
            .instances
            .remove(instance_id)
            .ok_or_else(|| AppError::instance_not_found(instance_id))?;
        Ok(())
    })?;

    let mut warnings = Vec::new();
    let instance_dir = paths.instance_dir(instance_id);
    if instance_dir.exists()
        && let Err(e) = fs::remove_dir_all(&instance_dir)
    {
        log::warn!(
            "Failed to remove instance directory {:?}: {}",
            instance_dir,
            e
        );
        warnings.push(CleanupWarning::new(format!(
            "Instance deleted, but failed to clean up directory {}: {e}",
            instance_dir.display()
        )));
    }

    Ok(warnings)
}

/// Fresh manifest row for the built-in instance: an *empty* version that is
/// resolved lazily on the first start/run. Never persist a marker field —
/// the fixed id is the whole contract.
pub(crate) fn builtin_instance_config() -> InstanceConfig {
    InstanceConfig {
        name: "Default".to_string(),
        version: String::new(),
        host: DEFAULT_INSTANCE_HOST.to_string(),
        port: 0,
        check_update_enabled: true,
    }
}

/// The built-in `default` instance always exists in the manifest. This is the
/// single place the guarantee is enforced, called from the `AppContext`
/// construction choke point (so GUI, CLI, and daemon all agree). It only
/// writes the manifest record — never network, environment setup, or deploy:
/// a fresh built-in row carries an *empty* version that is resolved lazily on
/// the first start/run. Materializing the data-dir skeleton here is what
/// makes `astr instance list` show `default` on a brand-new install.
pub fn ensure_builtin_instance(paths: &Paths) -> Result<()> {
    if AppManifest::load(paths)?
        .instances
        .contains_key(DEFAULT_INSTANCE_ID)
    {
        return Ok(());
    }
    paths.ensure_dirs()?;
    AppManifest::update(paths, |manifest| {
        manifest
            .instances
            .entry(DEFAULT_INSTANCE_ID.to_string())
            .or_insert_with(builtin_instance_config);
        Ok(())
    })
}

/// Lazily resolve and persist the version of an instance whose manifest
/// version is empty (a freshly ensured built-in `default`). Picks the newest
/// installed version, or fetches the latest stable release when none is
/// installed. Never touches the network when a version is already recorded.
/// Only called from run/start entry points, so creating the directory tree
/// here is exactly the spec'd first-run auto-init.
pub async fn ensure_instance_version(ctx: &AppContext, instance_id: &str) -> Result<()> {
    ctx.paths.ensure_dirs()?;
    ensure_builtin_instance(&ctx.paths)?;

    let manifest = AppManifest::load(&ctx.paths)?;
    let instance = manifest
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?;
    if !instance.version.trim().is_empty() {
        return Ok(());
    }

    let installed = manifest
        .installed_versions
        .last()
        .map(|v| v.version.clone());
    let version = match installed {
        Some(v) => v,
        None => {
            crate::github::fetch_latest_stable_release(&ctx.client, &ctx.paths, &ctx.config)
                .await?
                .tag_name
        }
    };

    AppManifest::update(&ctx.paths, |manifest| {
        let instance = manifest
            .instances
            .get_mut(instance_id)
            .ok_or_else(|| AppError::instance_not_found(instance_id))?;
        // Re-check under the lock: a concurrent first-run may have won.
        if instance.version.trim().is_empty() {
            instance.version = version.clone();
        }
        Ok(())
    })
}

#[derive(Debug, Clone, Default)]
pub struct UpdateInstanceOptions {
    pub name: Option<String>,
    pub version: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub check_update_enabled: Option<bool>,
}

fn update_instance_config(
    paths: &Paths,
    instance_id: &str,
    options: UpdateInstanceOptions,
) -> Result<()> {
    let id = instance_id.to_string();
    let host_owned = options.host.as_deref().map(normalize_instance_host);

    AppManifest::update(paths, move |manifest| {
        let instance = manifest
            .instances
            .get_mut(&id)
            .ok_or_else(|| AppError::instance_not_found(&id))?;

        if let Some(n) = options.name {
            instance.name = n;
        }
        if let Some(v) = options.version {
            instance.version = v;
        }
        if let Some(h) = host_owned {
            instance.host = h;
        }
        if let Some(p) = options.port {
            instance.port = p;
        }
        if let Some(c) = options.check_update_enabled {
            instance.check_update_enabled = c;
        }
        Ok(())
    })
}

/// Update an instance's name/host/port or run the full version-change pipeline:
/// backup → clear → deploy → restore data → update manifest → cleanup.
/// Does NOT start/stop the process; the caller orchestrates daemon stop/start.
pub async fn update_instance(
    ctx: &AppContext,
    instance_id: &str,
    options: UpdateInstanceOptions,
    sink: &dyn EventSink,
) -> Result<()> {
    validate_instance_id(instance_id)?;
    let paths = &ctx.paths;

    let new_version = {
        let manifest = AppManifest::load(paths)?;
        let instance = manifest
            .instances
            .get(instance_id)
            .ok_or_else(|| AppError::instance_not_found(instance_id))?;
        match options.version.as_deref() {
            Some(v) if instance.version != v => Some(v.to_string()),
            _ => None,
        }
    };

    if let Some(ref new_version) = new_version {
        ensure_version_archive(&ctx.client, paths, &ctx.config, new_version, Some(sink)).await?;
        let pending_auto_backup = find_pending_auto_backup(paths, instance_id)?;
        if let Some(pending) = pending_auto_backup {
            return Err(AppError::backup(format!(
                "Unresolved auto-backup {} ({}) from a previous upgrade exists. Restore it with 'astr backup restore {}' and verify your data before upgrading again.",
                pending.filename, pending.path, pending.filename
            )));
        }

        component::ensure_components_for_version(
            &ctx.client,
            paths,
            &ctx.config,
            new_version,
            Some(sink),
        )
        .await?;
        log::info!(
            "Updating instance {} to version {}",
            instance_id,
            new_version
        );

        let core_dir = paths.instance_core_dir(instance_id);
        emit_progress(sink, instance_id, "backup", "Backing up instance data...");
        let backup_path = if core_dir.join("data").exists() {
            Some(create_backup(paths, instance_id, true)?)
        } else {
            None
        };
        emit_progress(sink, instance_id, "backup", "Data backup complete");

        clear_core_and_venv(paths, instance_id)?;

        deploy_instance_core_with_version(ctx, instance_id, new_version, sink).await?;

        if let Some(ref bp) = backup_path {
            emit_progress(sink, instance_id, "restore", "Restoring instance data...");
            restore_data_to_instance(paths, bp, instance_id).map_err(|err| {
                AppError::backup(format!(
                    "Failed to restore auto-backup; backup kept at {bp}. Restore it manually with 'astr backup restore'. Original error: {err}"
                ))
            })?;
            emit_progress(sink, instance_id, "restore", "Data restore complete");
        }

        ensure_webui_for_version_after_restore(ctx, instance_id, new_version, sink).await?;

        update_instance_config(
            paths,
            instance_id,
            UpdateInstanceOptions {
                version: Some(new_version.clone()),
                ..options
            },
        )?;

        emit_progress(sink, instance_id, "done", "Update complete");
        Ok(())
    } else {
        update_instance_config(paths, instance_id, options)
    }
}

pub(crate) fn clear_core_and_venv(paths: &Paths, instance_id: &str) -> Result<()> {
    let core_dir = paths.instance_core_dir(instance_id);
    if core_dir.exists() {
        fs::remove_dir_all(&core_dir).map_err(|e| {
            AppError::io(format!(
                "Failed to remove core directory {:?}: {}",
                core_dir, e
            ))
        })?;
    }
    let venv_dir = paths.instance_venv_dir(instance_id);
    if venv_dir.exists() {
        fs::remove_dir_all(&venv_dir).map_err(|e| {
            AppError::io(format!(
                "Failed to remove venv directory {:?}: {}",
                venv_dir, e
            ))
        })?;
    }
    Ok(())
}

pub(crate) fn preserve_relative_paths(scope: RepairPreserveScope) -> Vec<PathBuf> {
    match scope {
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

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn normalize_host_defaults_blank_to_loopback() {
        assert_eq!(normalize_instance_host("  "), "127.0.0.1");
        assert_eq!(normalize_instance_host("0.0.0.0"), "0.0.0.0");
    }

    #[test]
    fn preserve_scopes_match_launcher_semantics() {
        assert!(preserve_relative_paths(RepairPreserveScope::DataDirectory).is_empty());
        assert_eq!(
            preserve_relative_paths(RepairPreserveScope::DatabaseOnly),
            vec![PathBuf::from("data_v4.db")]
        );
    }

    #[test]
    fn reserved_instance_id_covers_case_and_windows_equivalents() {
        // Windows folds case and strips TRAILING dots/spaces only.
        assert!(is_reserved_instance_id("default"));
        assert!(is_reserved_instance_id("Default"));
        assert!(is_reserved_instance_id("DEFAULT"));
        assert!(is_reserved_instance_id("default."));
        assert!(is_reserved_instance_id("default "));
        assert!(is_reserved_instance_id("default. "));
        assert!(!is_reserved_instance_id(" Default "));
        assert!(!is_reserved_instance_id("default2"));
        assert!(!is_reserved_instance_id("mydefault"));
        assert!(!is_reserved_instance_id(""));
        assert!(!is_reserved_instance_id("bot1"));
    }

    #[test]
    fn builtin_instance_is_ensured_and_never_duplicated() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("data");
        fs::create_dir_all(&root).expect("root");

        let paths = Paths::new(root).expect("paths");
        ensure_builtin_instance(&paths).expect("first ensure");
        ensure_builtin_instance(&paths).expect("second ensure");

        let manifest = AppManifest::load(&paths).expect("load");
        let instance = manifest
            .instances
            .get(DEFAULT_INSTANCE_ID)
            .expect("built-in row");
        assert_eq!(manifest.instances.len(), 1);
        assert_eq!(instance.name, "Default");
        assert!(instance.version.is_empty());
        assert_eq!(instance.host, DEFAULT_INSTANCE_HOST);

        // A legacy existing entry (e.g. migrated old default) is preserved.
        AppManifest::update(&paths, |m| {
            m.instances
                .get_mut(DEFAULT_INSTANCE_ID)
                .expect("row")
                .version = "v1.2.3".to_string();
            Ok(())
        })
        .expect("seed version");
        ensure_builtin_instance(&paths).expect("re-ensure");
        let manifest = AppManifest::load(&paths).expect("reload");
        assert_eq!(manifest.instances[DEFAULT_INSTANCE_ID].version, "v1.2.3");
    }

    #[test]
    fn builtin_instance_materializes_on_fresh_data_dir() {
        // `astr instance list` on a brand-new install must already show the
        // built-in instance (spec: no network/env initialization, just the
        // manifest record).
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("fresh");
        assert!(!root.exists());
        let paths = Paths::new(root.clone()).expect("paths");

        ensure_builtin_instance(&paths).expect("ensure on fresh dir");

        assert!(root.exists());
        let manifest = AppManifest::load(&paths).expect("load");
        assert!(manifest.instances.contains_key(DEFAULT_INSTANCE_ID));
    }

    #[test]
    fn create_rejects_reserved_id_and_delete_rejects_builtin() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("data");
        fs::create_dir_all(&root).expect("root");
        let paths = Paths::new(root).expect("paths");

        for bad in ["default", "Default", "default.", "default "] {
            let err = create_instance_with_id(
                &paths,
                CreateInstanceOptions {
                    id: Some(bad.to_string()),
                    name: "x".to_string(),
                    version: "v1.0.0".to_string(),
                    host: String::new(),
                    port: 0,
                },
            )
            .expect_err("reserved id must be rejected before any side effect");
            assert!(
                err.to_string().contains("built-in"),
                "unexpected error for {bad}: {err}"
            );
        }
        assert!(!paths.instances_dir().exists() || !paths.instance_dir("default").exists());

        let err = delete_instance(&paths, "default").expect_err("built-in delete rejected");
        assert!(err.to_string().contains("cannot be removed"));
    }
}
