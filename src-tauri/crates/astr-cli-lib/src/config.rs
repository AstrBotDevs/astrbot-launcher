//! Persistent configuration (`config.toml`) and instance/version manifest (`manifest.json`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::locking::FileLock;
use crate::paths::{Paths, write_atomic};

pub const DEFAULT_INSTANCE_HOST: &str = "127.0.0.1";

fn default_true() -> bool {
    true
}

fn default_startup_timeout() -> u64 {
    900
}

fn default_shutdown_timeout() -> u64 {
    60
}

fn default_log_max_bytes() -> u64 {
    10 * 1024 * 1024
}

fn default_log_keep_files() -> usize {
    5
}

/// User-facing CLI configuration stored in `<data_dir>/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub mainland_acceleration: bool,
    pub github_proxy: String,
    pub proxy_url: String,
    pub proxy_port: String,
    pub proxy_username: String,
    pub proxy_password: String,
    pub pypi_mirror: String,
    pub nodejs_mirror: String,
    pub npm_registry: String,
    pub check_instance_update: bool,
    /// Do not inherit the host system PATH into instance processes.
    pub ignore_external_path: bool,
    pub use_short_instance_id: bool,
    pub lock_check_extension_whitelist: bool,
    /// Seconds to wait for the Core readiness log line before failing startup.
    pub startup_timeout_secs: u64,
    /// Seconds to wait for graceful Core shutdown before force killing.
    pub shutdown_timeout_secs: u64,
    /// Per-instance log rotation size in bytes.
    pub log_max_bytes: u64,
    /// Number of rotated log files retained per instance.
    pub log_keep_files: usize,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            mainland_acceleration: false,
            github_proxy: String::new(),
            proxy_url: String::new(),
            proxy_port: String::new(),
            proxy_username: String::new(),
            proxy_password: String::new(),
            pypi_mirror: String::new(),
            nodejs_mirror: String::new(),
            npm_registry: String::new(),
            check_instance_update: true,
            ignore_external_path: false,
            use_short_instance_id: true,
            lock_check_extension_whitelist: false,
            startup_timeout_secs: default_startup_timeout(),
            shutdown_timeout_secs: default_shutdown_timeout(),
            log_max_bytes: default_log_max_bytes(),
            log_keep_files: default_log_keep_files(),
        }
    }
}

impl AppConfig {
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.config_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| AppError::config(format!("Failed to read {}: {e}", path.display())))?;
        toml::from_str(&raw)
            .map_err(|e| AppError::config(format!("Invalid config file {}: {e}", path.display())))
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        let _lock = FileLock::acquire(paths, "config", Duration::from_secs(10))?;
        self.save_locked(paths)
    }

    pub fn save_locked(&self, paths: &Paths) -> Result<()> {
        let content = toml::to_string_pretty(self)
            .map_err(|e| AppError::config(format!("Failed to serialize config: {e}")))?;
        write_atomic(&paths.config_file(), content.as_bytes())
    }

    pub fn update<T>(paths: &Paths, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let _lock = FileLock::acquire(paths, "config", Duration::from_secs(10))?;
        let mut config = Self::load(paths)?;
        let out = f(&mut config)?;
        config.save_locked(paths)?;
        Ok(out)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstanceConfig {
    pub name: String,
    pub version: String,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default = "default_true")]
    pub check_update_enabled: bool,
}

fn default_host() -> String {
    DEFAULT_INSTANCE_HOST.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledVersion {
    pub version: String,
    pub zip_path: String,
    /// Lowercase hex SHA-256 of the cached archive, recorded at download time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppManifest {
    pub instances: BTreeMap<String, InstanceConfig>,
    pub installed_versions: Vec<InstalledVersion>,
}

impl AppManifest {
    /// Read the manifest from disk. Never locks: callers that are about to
    /// write must go through [`Self::update`], which re-reads inside the lock.
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.manifest_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| AppError::config(format!("Failed to read {}: {e}", path.display())))?;
        serde_json::from_str(&raw)
            .map_err(|e| AppError::config(format!("Invalid manifest file {}: {e}", path.display())))
    }

    pub fn save_locked(&self, paths: &Paths) -> Result<()> {
        let content = serde_json::to_vec_pretty(self)
            .map_err(|e| AppError::config(format!("Failed to serialize manifest: {e}")))?;
        write_atomic(&paths.manifest_file(), &content)
    }

    /// Transactional read-modify-write guarded by a cross-process file lock.
    ///
    /// Re-reads the manifest *inside* the lock so concurrent CLI processes never
    /// overwrite each other's changes with a stale snapshot.
    pub fn update<T>(paths: &Paths, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let _lock = FileLock::acquire(paths, "manifest", Duration::from_secs(15))?;
        let mut manifest = Self::load(paths)?;
        let out = f(&mut manifest)?;
        manifest.save_locked(paths)?;
        Ok(out)
    }
}

/// Validate that an instance ID stays within one child directory component.
pub fn validate_instance_id(instance_id: &str) -> Result<()> {
    let normalized = instance_id.trim_end_matches(' ');
    if normalized.trim_end_matches('.').is_empty()
        || instance_id.contains(['/', '\\', ':', '\0'])
        || instance_id == "."
        || instance_id == ".."
    {
        return Err(AppError::config(
            "Instance id must be a single non-empty directory name (no '/', '\\', ':' or trailing dots/spaces)",
        ));
    }
    Ok(())
}

pub fn validate_version_tag(version: &str) -> Result<()> {
    let is_safe = !version.is_empty()
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'));
    if !is_safe {
        return Err(AppError::version_not_found(version));
    }
    Ok(())
}

pub fn resolve_version_zip_path(paths: &Paths, version: &str) -> Result<std::path::PathBuf> {
    validate_version_tag(version)?;
    let versions_dir = paths.versions_dir();
    fs::create_dir_all(&versions_dir)
        .map_err(|e| AppError::io(format!("Failed to create versions dir: {e}")))?;
    let versions_canonical = versions_dir
        .canonicalize()
        .map_err(|e| AppError::io(format!("Failed to resolve versions dir: {e}")))?;
    let zip_path = paths.version_zip_path(version);
    if zip_path.exists() {
        let canonical = zip_path
            .canonicalize()
            .map_err(|e| AppError::io(format!("Failed to resolve version zip path: {e}")))?;
        if !canonical.starts_with(&versions_canonical) {
            return Err(AppError::io(
                "Version zip path is outside versions directory",
            ));
        }
        return Ok(canonical);
    }
    Ok(zip_path)
}

pub fn resolve_backup_path(
    paths: &Paths,
    backup_path: &str,
    require_exists: bool,
) -> Result<std::path::PathBuf> {
    let backups_dir = paths.backups_dir();
    fs::create_dir_all(&backups_dir)
        .map_err(|e| AppError::backup(format!("Failed to create backups dir: {e}")))?;
    let backups_canonical = backups_dir
        .canonicalize()
        .map_err(|e| AppError::backup(format!("Failed to resolve backups dir: {e}")))?;

    let file_name = Path::new(backup_path)
        .file_name()
        .ok_or_else(|| AppError::backup("Invalid backup path"))?;
    let candidate = backups_dir.join(file_name);
    let lower = candidate
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !(lower.ends_with(".zip") || lower.ends_with(".tar.gz")) {
        return Err(AppError::backup("Invalid backup filename"));
    }
    if !candidate.exists() {
        if require_exists {
            return Err(AppError::backup(format!(
                "Backup not found: {}",
                candidate.display()
            )));
        }
        return Ok(candidate);
    }
    let canonical = candidate
        .canonicalize()
        .map_err(|e| AppError::backup(format!("Failed to resolve backup path: {e}")))?;
    if !canonical.starts_with(&backups_canonical) {
        return Err(AppError::backup("Backup path is outside backups directory"));
    }
    Ok(canonical)
}

pub const INSTANCE_ID_LENGTH: usize = 16;
pub const INSTANCE_ID_ALPHABET: [char; 36] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i',
    'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z',
];

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_partial_defaults() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        let cfg = AppConfig {
            mainland_acceleration: true,
            pypi_mirror: "https://mirrors.example/simple".to_string(),
            ..AppConfig::default()
        };
        cfg.save(&paths).expect("save");

        let loaded = AppConfig::load(&paths).expect("load");
        assert_eq!(loaded, cfg);

        fs::write(paths.config_file(), "mainland_acceleration = true\n").expect("write partial");
        let partial = AppConfig::load(&paths).expect("load partial");
        assert!(partial.mainland_acceleration);
    }

    #[test]
    fn manifest_updates_are_atomic_and_persistent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        AppManifest::update(&paths, |m| {
            m.instances.insert(
                "default".to_string(),
                InstanceConfig {
                    name: "Default".to_string(),
                    version: "v4.15.0".to_string(),
                    host: DEFAULT_INSTANCE_HOST.to_string(),
                    port: 0,
                    check_update_enabled: true,
                },
            );
            Ok(())
        })
        .expect("update");

        let loaded = AppManifest::load(&paths).expect("load");
        assert_eq!(loaded.instances["default"].version, "v4.15.0");
    }
}
