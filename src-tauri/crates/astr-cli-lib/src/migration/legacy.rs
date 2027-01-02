//! Read-only decoding of legacy Launcher `data.redb` and pre-redb TOML files.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use redb::{ReadableDatabase as _, TableDefinition, TableHandle as _};
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::error::{AppError, Result};

const CONFIG_TABLE: TableDefinition<u8, &[u8]> = TableDefinition::new("app_config");
const MANIFEST_TABLE: TableDefinition<u8, &[u8]> = TableDefinition::new("app_manifest");
const ROOT_ROW_KEY: u8 = 0;

const MANIFEST_FIELDS: [&str; 3] = [
    "instances",
    "installed_versions",
    "tracked_instances_snapshot",
];
const DESKTOP_FIELDS: [&str; 4] = [
    "close_to_tray",
    "autostart_minimize_to_tray",
    "persist_instance_state",
    "theme_preference",
];

fn default_true() -> bool {
    true
}

/// Mirrors the v0.3.x `AppConfig` JSON/TOML layout (also used as the embedded
/// manifest container in pre-redb `config.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyAppConfig {
    #[serde(default)]
    pub mainland_acceleration: bool,
    #[serde(default)]
    pub github_proxy: String,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default)]
    pub proxy_port: String,
    #[serde(default)]
    pub proxy_username: String,
    #[serde(default)]
    pub proxy_password: String,
    #[serde(default)]
    pub pypi_mirror: String,
    #[serde(default)]
    pub nodejs_mirror: String,
    #[serde(default)]
    pub npm_registry: String,
    #[serde(default)]
    pub use_uv_for_deps: bool,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default)]
    pub autostart_minimize_to_tray: bool,
    #[serde(default = "default_true")]
    pub check_instance_update: bool,
    #[serde(default)]
    pub persist_instance_state: bool,
    #[serde(default)]
    pub ignore_external_path: bool,
    #[serde(default = "default_true")]
    pub use_short_instance_id: bool,
    #[serde(default)]
    pub lock_check_extension_whitelist: bool,
    #[serde(default)]
    pub theme_preference: String,
    #[serde(default)]
    pub instances: HashMap<String, LegacyInstanceConfig>,
    #[serde(default)]
    pub installed_versions: Vec<LegacyInstalledVersion>,
    #[serde(default)]
    pub tracked_instances_snapshot: Vec<String>,
}

impl Default for LegacyAppConfig {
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
            use_uv_for_deps: false,
            close_to_tray: true,
            autostart_minimize_to_tray: false,
            check_instance_update: true,
            persist_instance_state: false,
            ignore_external_path: false,
            use_short_instance_id: true,
            lock_check_extension_whitelist: false,
            theme_preference: "system".to_string(),
            instances: HashMap::new(),
            installed_versions: Vec::new(),
            tracked_instances_snapshot: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyInstanceConfig {
    pub name: String,
    pub version: String,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub created_at: String,
    #[serde(default = "default_true")]
    pub check_update_enabled: bool,
}

fn default_host() -> String {
    crate::config::DEFAULT_INSTANCE_HOST.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyInstalledVersion {
    pub version: String,
    pub zip_path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LegacyAppManifest {
    #[serde(default)]
    pub instances: HashMap<String, LegacyInstanceConfig>,
    #[serde(default)]
    pub installed_versions: Vec<LegacyInstalledVersion>,
    #[serde(default)]
    pub tracked_instances_snapshot: Vec<String>,
}

/// Desktop-only preferences extracted into `<data_dir>/desktop.json`.
/// Field names and defaults match `src-tauri/src/desktop_prefs.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyDesktopPrefs {
    pub theme_preference: String,
    pub close_to_tray: bool,
    pub autostart_minimize_to_tray: bool,
    pub persist_instance_state: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LegacyState {
    pub config: Option<LegacyAppConfig>,
    pub manifest: Option<LegacyAppManifest>,
    /// True when any legacy launcher source (`data.redb`, desktop keys in
    /// `config.toml`, `manifest.toml`, or legacy python dirs) was found.
    pub has_legacy_sources: bool,
}

impl LegacyAppConfig {
    pub fn shared_config(&self) -> AppConfig {
        AppConfig {
            mainland_acceleration: self.mainland_acceleration,
            github_proxy: self.github_proxy.clone(),
            proxy_url: self.proxy_url.clone(),
            proxy_port: self.proxy_port.clone(),
            proxy_username: self.proxy_username.clone(),
            proxy_password: self.proxy_password.clone(),
            pypi_mirror: self.pypi_mirror.clone(),
            nodejs_mirror: self.nodejs_mirror.clone(),
            npm_registry: self.npm_registry.clone(),
            check_instance_update: self.check_instance_update,
            ignore_external_path: self.ignore_external_path,
            use_short_instance_id: self.use_short_instance_id,
            lock_check_extension_whitelist: self.lock_check_extension_whitelist,
            ..AppConfig::default()
        }
    }

    pub fn desktop_prefs(&self) -> LegacyDesktopPrefs {
        let theme = match self.theme_preference.as_str() {
            "light" | "dark" => self.theme_preference.clone(),
            _ => "system".to_string(),
        };
        LegacyDesktopPrefs {
            theme_preference: theme,
            close_to_tray: self.close_to_tray,
            autostart_minimize_to_tray: self.autostart_minimize_to_tray,
            persist_instance_state: self.persist_instance_state,
        }
    }

    pub fn embedded_manifest(&self) -> LegacyAppManifest {
        LegacyAppManifest {
            instances: self.instances.clone(),
            installed_versions: self.installed_versions.clone(),
            tracked_instances_snapshot: self.tracked_instances_snapshot.clone(),
        }
    }
}

fn toml_has_any_key(content: &str, keys: &[&str]) -> bool {
    toml::from_str::<toml::Value>(content)
        .ok()
        .and_then(|v| v.as_table().cloned())
        .is_some_and(|table| keys.iter().any(|k| table.contains_key(*k)))
}

/// Whether an existing `config.toml` is a pre-redb Launcher file rather than a
/// native `astr` CLI config file.
pub fn is_legacy_launcher_toml(content: &str) -> bool {
    toml_has_any_key(content, &DESKTOP_FIELDS) || toml_has_any_key(content, &["use_uv_for_deps"])
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AppError::io(format!(
            "Failed to read {}: {e}",
            path.display()
        ))),
    }
}

fn read_redb_row(db: &redb::ReadOnlyDatabase, table_name: &str) -> Result<Option<Vec<u8>>> {
    let def = TableDefinition::<u8, &[u8]>::new(table_name);
    let txn = db
        .begin_read()
        .map_err(|e| AppError::config(format!("Failed to begin read transaction: {e}")))?;
    let table = match txn.open_table(def) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(e) => {
            return Err(AppError::config(format!(
                "Failed to open table {table_name}: {e}"
            )));
        }
    };
    let row = table
        .get(ROOT_ROW_KEY)
        .map_err(|e| AppError::config(format!("Failed to read {table_name}: {e}")))?;
    Ok(row.map(|guard| guard.value().to_vec()))
}

fn merge_manifest(target: &mut LegacyAppManifest, source: &LegacyAppManifest) {
    for (id, inst) in &source.instances {
        target
            .instances
            .entry(id.clone())
            .or_insert_with(|| inst.clone());
    }
    for v in &source.installed_versions {
        if !target
            .installed_versions
            .iter()
            .any(|x| x.version == v.version)
        {
            target.installed_versions.push(v.clone());
        }
    }
    for id in &source.tracked_instances_snapshot {
        if !target.tracked_instances_snapshot.contains(id) {
            target.tracked_instances_snapshot.push(id.clone());
        }
    }
}

/// Load legacy state from a staged copy of `data.redb` (when present) and
/// legacy TOML files in `root`. Never mutates the source files.
pub fn load_legacy_state(root: &Path, staged_redb: Option<&Path>) -> Result<LegacyState> {
    let mut config_from_redb: Option<LegacyAppConfig> = None;
    let mut manifest_from_redb: Option<LegacyAppManifest> = None;
    let mut has_legacy_sources = false;

    if let Some(db_path) = staged_redb {
        has_legacy_sources = true;
        let db = redb::ReadOnlyDatabase::open(db_path).map_err(|e| {
            AppError::config(format!("Failed to open staged data.redb read-only: {e}"))
        })?;
        if let Some(raw) = read_redb_row(&db, CONFIG_TABLE.name())? {
            config_from_redb = Some(serde_json::from_slice(&raw).map_err(|e| {
                AppError::config(format!("Corrupted app_config record in data.redb: {e}"))
            })?);
        }
        if let Some(raw) = read_redb_row(&db, MANIFEST_TABLE.name())? {
            manifest_from_redb = Some(serde_json::from_slice(&raw).map_err(|e| {
                AppError::config(format!("Corrupted app_manifest record in data.redb: {e}"))
            })?);
        }
    }

    let config_toml = read_optional(&root.join("config.toml"))?;
    let manifest_toml = read_optional(&root.join("manifest.toml"))?;

    let mut config_from_toml: Option<LegacyAppConfig> = None;
    let mut manifest_from_config: Option<LegacyAppManifest> = None;
    if let Some(content) = config_toml.as_deref()
        && is_legacy_launcher_toml(content)
    {
        has_legacy_sources = true;
        let parsed: LegacyAppConfig = toml::from_str(content)
            .map_err(|e| AppError::config(format!("Failed to parse legacy config.toml: {e}")))?;
        if toml_has_any_key(content, &MANIFEST_FIELDS) {
            manifest_from_config = Some(parsed.embedded_manifest());
        }
        config_from_toml = Some(parsed);
    }

    let manifest_from_file = match manifest_toml.as_deref() {
        Some(content) => {
            has_legacy_sources = true;
            Some(
                toml::from_str::<LegacyAppManifest>(content)
                    .map_err(|e| AppError::config(format!("Failed to parse manifest.toml: {e}")))?,
            )
        }
        None => None,
    };

    let merged_toml_manifest = match (manifest_from_file, manifest_from_config) {
        (Some(mut file_m), Some(cfg_m)) => {
            merge_manifest(&mut file_m, &cfg_m);
            Some(file_m)
        }
        (Some(file_m), None) => Some(file_m),
        (None, Some(cfg_m)) => Some(cfg_m),
        (None, None) => None,
    };

    for legacy_dir in ["python", "compat_python"] {
        if root.join(legacy_dir).is_dir() {
            has_legacy_sources = true;
        }
    }

    let mut manifest = manifest_from_redb.or(merged_toml_manifest);
    if let (Some(base), Some(extra)) = (manifest.as_mut(), config_from_toml.as_ref()) {
        let embedded = extra.embedded_manifest();
        if !embedded.instances.is_empty()
            || !embedded.installed_versions.is_empty()
            || !embedded.tracked_instances_snapshot.is_empty()
        {
            merge_manifest(base, &embedded);
        }
    }

    Ok(LegacyState {
        config: config_from_redb.or(config_from_toml),
        manifest,
        has_legacy_sources,
    })
}
