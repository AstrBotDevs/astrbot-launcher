//! Crash-safe, idempotent in-place import of legacy AstrBot Launcher v0.3.x
//! data directories into the shared `astr` layout.
//!
//! This module runs before any `AppContext` initialization. Every function
//! takes explicit [`Paths`] / [`Path`] arguments and never touches global
//! caches or the live `data.redb` (which is copied to staging and opened
//! strictly read-only).

mod legacy;
mod python_dirs;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::backup::list_backups;
use crate::config::{
    AppManifest, InstalledVersion, InstanceConfig, validate_instance_id, validate_version_tag,
};
use crate::error::{AppError, Result};
use crate::locking::FileLock;
use crate::paths::{Paths, write_atomic};
use crate::runtime::desired::{should_restore_instances, update_desired_running};

use legacy::{
    LegacyAppConfig, LegacyAppManifest, LegacyDesktopPrefs, is_legacy_launcher_toml,
    load_legacy_state,
};
use python_dirs::migrate_legacy_python_dirs;

pub const IMPORT_MARKER_FILE: &str = ".launcher-import-v1.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    Imported,
    /// The previous import completed (marker read back), or nothing to import.
    AlreadyImported,
    /// Legacy data was detected but could not be decoded; existing files were
    /// left untouched. Shown to the user once, then retried on later runs only
    /// when no marker could be persisted.
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherImportReport {
    pub status: ImportStatus,
    pub instances_imported: usize,
    pub versions_imported: usize,
    pub backups_found: usize,
    pub corrupted_backups: Vec<String>,
    pub warnings: Vec<String>,
}

impl LauncherImportReport {
    fn new(status: ImportStatus) -> Self {
        Self {
            status,
            instances_imported: 0,
            versions_imported: 0,
            backups_found: 0,
            corrupted_backups: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

/// Import legacy Launcher data in-place if not already completed.
pub fn import_launcher_data(paths: &Paths) -> Result<LauncherImportReport> {
    if let Some(report) = read_existing_marker(paths) {
        return Ok(report);
    }

    let _lock = FileLock::acquire(paths, "launcher-import", Duration::from_secs(30))?;

    if let Some(report) = read_existing_marker(paths) {
        return Ok(report);
    }

    let root = paths.root();
    let redb_path = root.join("data.redb");
    let has_legacy_files = redb_path.is_file()
        || root.join("manifest.toml").is_file()
        || (root.join("config.toml").is_file()
            && fs::read_to_string(root.join("config.toml"))
                .map(|s| is_legacy_launcher_toml(&s))
                .unwrap_or(false))
        || root.join("python").is_dir()
        || root.join("compat_python").is_dir();

    if !has_legacy_files {
        // Nothing to import: record the tombstone so future launches skip
        // the legacy scan cheaply.
        let report = LauncherImportReport::new(ImportStatus::AlreadyImported);
        write_marker(paths, &report)?;
        return Ok(report);
    }

    let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S_%3f");
    // The staged redb copy is transient scratch space: a dot-prefixed sibling
    // of the data root, always removed after the attempt (barring a hard crash).
    let staging_dir = root.join(format!(".import-staging-{stamp}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&staging_dir).map_err(|e| {
        AppError::io(format!(
            "Failed to create staging dir {}: {e}",
            staging_dir.display()
        ))
    })?;

    let result = run_import(paths, &redb_path, &staging_dir);
    if let Err(err) = fs::remove_dir_all(&staging_dir) {
        log::debug!(
            "Failed to clean staging dir {}: {err}",
            staging_dir.display()
        );
    }
    result
}

fn read_existing_marker(paths: &Paths) -> Option<LauncherImportReport> {
    let path = paths.root().join(IMPORT_MARKER_FILE);
    let raw = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<LauncherImportReport>(&raw) {
        Ok(mut report) => {
            report.status = ImportStatus::AlreadyImported;
            Some(report)
        }
        Err(err) => {
            log::warn!("Ignoring unreadable import marker: {err}");
            None
        }
    }
}

fn write_marker(paths: &Paths, report: &LauncherImportReport) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(report)
        .map_err(|e| AppError::config(format!("Failed to serialize import report: {e}")))?;
    write_atomic(&paths.root().join(IMPORT_MARKER_FILE), &bytes)
}

fn run_import(paths: &Paths, redb_path: &Path, staging_dir: &Path) -> Result<LauncherImportReport> {
    let staged_redb = if redb_path.is_file() {
        let dst = staging_dir.join("data.redb");
        fs::copy(redb_path, &dst)
            .map_err(|e| AppError::io(format!("Failed to stage {}: {e}", redb_path.display())))?;
        Some(dst)
    } else {
        None
    };

    // Corrupt legacy data must never prevent the launcher from starting:
    // degrade to a one-time user-facing warning instead of aborting setup.
    let legacy = match load_legacy_state(paths.root(), staged_redb.as_deref()) {
        Ok(legacy) => legacy,
        Err(err) => {
            log::error!("Failed to decode legacy Launcher data: {err}");
            let mut report = LauncherImportReport::new(ImportStatus::Failed);
            report
                .warnings
                .push(format!("无法读取旧版启动器数据（已保留原文件）：{err}"));
            if let Err(marker_err) = write_marker(paths, &report) {
                log::error!("Failed to persist import marker: {marker_err}");
            }
            return Ok(report);
        }
    };
    if !legacy.has_legacy_sources {
        let report = LauncherImportReport::new(ImportStatus::AlreadyImported);
        write_marker(paths, &report)?;
        return Ok(report);
    }

    let mut report = LauncherImportReport::new(ImportStatus::Imported);

    let empty_manifest = LegacyAppManifest::default();
    let legacy_manifest = legacy.manifest.as_ref().unwrap_or(&empty_manifest);
    let imported_manifest = convert_manifest(legacy_manifest, paths, &mut report.warnings);

    // Every entry point (GUI, CLI, daemon) runs this import BEFORE creating
    // any native state, and the marker suppresses re-import, so the live
    // manifest can only be non-empty after an interrupted earlier attempt.
    // "Existing rows win" keeps such a partial state intact and makes retries
    // idempotent; it never clobbers rows we did not write.
    let final_manifest = merge_into_manifest(paths, imported_manifest)?;
    report.instances_imported = legacy_manifest.instances.len();
    report.versions_imported = legacy_manifest.installed_versions.len();

    let legacy_cfg = legacy.config.clone().unwrap_or_default();
    let imported_prefs = legacy_cfg.desktop_prefs();
    import_shared_config(paths, &legacy_cfg)?;
    import_desktop_prefs(paths, &imported_prefs)?;

    migrate_legacy_python_dirs(paths.root(), &mut report.warnings);

    if should_restore_instances(paths) && !legacy_manifest.tracked_instances_snapshot.is_empty() {
        update_desired_running(paths, |desired| {
            for id in &legacy_manifest.tracked_instances_snapshot {
                if final_manifest.instances.contains_key(id) {
                    desired.insert(id.clone());
                }
            }
            Ok(())
        })?;
    }

    let backups = list_backups(paths)?;
    report.backups_found = backups.len();
    report.corrupted_backups = backups
        .iter()
        .filter(|b| b.corrupted)
        .map(|b| b.filename.clone())
        .collect();

    write_marker(paths, &report)?;
    Ok(report)
}

fn convert_manifest(
    legacy: &LegacyAppManifest,
    paths: &Paths,
    warnings: &mut Vec<String>,
) -> AppManifest {
    let mut instances = std::collections::BTreeMap::new();
    for (id, inst) in &legacy.instances {
        if let Err(err) = validate_instance_id(id) {
            warnings.push(format!("Skipped invalid legacy instance id '{id}': {err}"));
            continue;
        }
        instances.insert(
            id.clone(),
            InstanceConfig {
                name: inst.name.clone(),
                version: inst.version.clone(),
                host: inst.host.clone(),
                port: inst.port,
                check_update_enabled: inst.check_update_enabled,
            },
        );
    }

    let mut installed_versions = Vec::new();
    let mut seen = BTreeSet::new();
    for v in &legacy.installed_versions {
        if validate_version_tag(&v.version).is_err() {
            warnings.push(format!(
                "Skipped invalid legacy version tag '{}'",
                v.version
            ));
            continue;
        }
        if seen.insert(v.version.clone()) {
            installed_versions.push(InstalledVersion {
                version: v.version.clone(),
                zip_path: v.zip_path.clone(),
                sha256: None,
            });
        }
    }

    // Preserve any manually placed `.zip` archives in `versions/` that were
    // not recorded in the legacy manifest.
    if let Ok(entries) = fs::read_dir(paths.versions_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(tag) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".zip"))
            else {
                continue;
            };
            if validate_version_tag(tag).is_ok() && seen.insert(tag.to_string()) {
                installed_versions.push(InstalledVersion {
                    version: tag.to_string(),
                    zip_path: path.to_string_lossy().into_owned(),
                    sha256: None,
                });
            }
        }
    }

    AppManifest {
        instances,
        installed_versions,
    }
}

/// Merge imported legacy rows into the live manifest under the cross-process
/// `manifest` lock, so concurrent writers can never lose an update between
/// our read and our save. Existing rows always win; only genuinely new rows
/// are inserted, which also makes an interrupted import's retry a no-op.
fn merge_into_manifest(paths: &Paths, imported: AppManifest) -> Result<AppManifest> {
    AppManifest::update(paths, |existing| {
        for (id, inst) in imported.instances {
            existing.instances.entry(id).or_insert(inst);
        }
        for v in imported.installed_versions {
            if !existing
                .installed_versions
                .iter()
                .any(|x| x.version == v.version)
            {
                existing.installed_versions.push(v);
            }
        }
        Ok(existing.clone())
    })
}

/// Adopt the legacy shared settings as the native config. A native (non-legacy)
/// config can only appear here after an interrupted earlier attempt, whose
/// values must be kept — `AppConfig::save` takes the cross-process `config`
/// lock.
fn import_shared_config(paths: &Paths, legacy_cfg: &LegacyAppConfig) -> Result<()> {
    let config_path = paths.config_file();
    let is_native_config = fs::read_to_string(&config_path)
        .map(|s| !is_legacy_launcher_toml(&s))
        .unwrap_or(false);
    if is_native_config {
        return Ok(());
    }
    legacy_cfg.shared_config().save(paths)
}

fn import_desktop_prefs(paths: &Paths, imported: &LegacyDesktopPrefs) -> Result<()> {
    let path = paths.root().join("desktop.json");
    if path.is_file() {
        // Same interrupted-retry case as the config: never overwrite.
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(imported)
        .map_err(|e| AppError::config(format!("Failed to serialize desktop preferences: {e}")))?;
    write_atomic(&path, &bytes)
}
