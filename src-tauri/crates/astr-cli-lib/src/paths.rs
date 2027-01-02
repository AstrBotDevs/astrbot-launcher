//! Centralized filesystem layout for astr-cli.
//!
//! Root data directory resolution order (shared by the CLI, the desktop
//! launcher, and the daemon):
//! 1. `--data-dir` CLI flag / explicit override
//! 2. `ASTR_DATA_DIR` environment variable
//! 3. `<config_dir>/com.github.raven95676.astrbot-launcher/.data-dir.json`
//!    (`data_dir` field; invalid entries are ignored with a warning)
//! 4. `~/.astrbot_launcher`

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};

pub const DEFAULT_INSTANCE_ID: &str = "default";
pub const DATA_DIR_ENV: &str = "ASTR_DATA_DIR";
/// Config subdirectory (under `dirs::config_dir()`) holding the data-dir override.
pub const DATA_DIR_OVERRIDE_SUBDIR: &str = "com.github.raven95676.astrbot-launcher";
/// JSON file mapping `{"data_dir": "<absolute path>"}`; overrides the default root.
pub const DATA_DIR_OVERRIDE_FILE: &str = ".data-dir.json";

const DEFAULT_DATA_DIR_NAME: &str = ".astrbot_launcher";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    root: PathBuf,
}

impl Paths {
    pub fn new(root: PathBuf) -> Result<Self> {
        if root.as_os_str().is_empty() {
            return Err(AppError::config("Data directory cannot be empty"));
        }
        if !root.is_absolute() {
            return Err(AppError::config(format!(
                "Data directory must be an absolute path: {}",
                root.display()
            )));
        }
        if root.is_file() {
            return Err(AppError::config(format!(
                "Data directory path exists as a file: {}",
                root.display()
            )));
        }
        Ok(Self { root })
    }

    pub fn resolve(override_dir: Option<&Path>) -> Result<Self> {
        Self::new(resolve_data_root(override_dir)?)
    }

    pub fn default_dir() -> Result<Self> {
        Self::new(default_data_root_from(dirs::home_dir().as_deref())?)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn manifest_file(&self) -> PathBuf {
        self.root.join("manifest.json")
    }

    pub fn version_list_cache_file(&self) -> PathBuf {
        self.root.join("version_list.json")
    }

    pub fn components_dir(&self) -> PathBuf {
        self.root.join("components")
    }

    pub fn component_dir(&self, name: &str) -> PathBuf {
        self.components_dir().join(name)
    }

    pub fn python_runtime_dir(&self, runtime: &str) -> PathBuf {
        self.component_dir("python").join(runtime)
    }

    pub fn uv_cache_dir(&self) -> PathBuf {
        self.component_dir("uv").join("cache")
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.root.join("versions")
    }

    pub fn version_zip_path(&self, version: &str) -> PathBuf {
        self.versions_dir().join(format!("{version}.zip"))
    }

    pub fn instances_dir(&self) -> PathBuf {
        self.root.join("instances")
    }

    pub fn instance_dir(&self, instance_id: &str) -> PathBuf {
        self.instances_dir().join(instance_id)
    }

    pub fn instance_core_dir(&self, instance_id: &str) -> PathBuf {
        self.instance_dir(instance_id).join("core")
    }

    pub fn instance_venv_dir(&self, instance_id: &str) -> PathBuf {
        self.instance_dir(instance_id).join("venv")
    }

    pub fn instance_logs_dir(&self, instance_id: &str) -> PathBuf {
        self.instance_dir(instance_id).join("logs")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    pub fn locks_dir(&self) -> PathBuf {
        self.root.join(".locks")
    }

    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    pub fn desired_state_file(&self) -> PathBuf {
        self.run_dir().join("desired-state.json")
    }

    pub fn daemon_log_file(&self) -> PathBuf {
        self.root.join("logs").join("daemon.log")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            self.root.clone(),
            self.components_dir(),
            self.versions_dir(),
            self.instances_dir(),
            self.backups_dir(),
            self.locks_dir(),
            self.run_dir(),
            self.root.join("logs"),
        ] {
            fs::create_dir_all(&dir).map_err(|e| {
                AppError::io(format!("Failed to create directory {}: {e}", dir.display()))
            })?;
        }
        Ok(())
    }

    /// Prove a directory is writable by creating and removing a probe file.
    pub fn probe_writable(&self) -> Result<()> {
        let probe = self
            .root
            .join(format!(".write-probe-{}", uuid::Uuid::new_v4()));
        fs::write(&probe, b"probe").map_err(|e| {
            AppError::io(format!(
                "Data directory {} is not writable: {e}",
                self.root.display()
            ))
        })?;
        if let Err(e) = fs::remove_file(&probe) {
            log::warn!("Failed to remove write-probe file {:?}: {}", probe, e);
        }
        Ok(())
    }
}

/// Resolve the shared data root following the module-level rule: explicit
/// override > `ASTR_DATA_DIR` env > override file > default directory.
///
/// This is the single source of truth used by the CLI, the desktop launcher,
/// and the daemon entry points, so all of them always land in the same data
/// universe. Spawners pass their resolved root to the daemon as an explicit
/// `--data-dir`, which is the output of this same rule, not a competing one.
pub fn resolve_data_root(explicit: Option<&Path>) -> Result<PathBuf> {
    resolve_data_root_from(
        explicit,
        std::env::var_os(DATA_DIR_ENV).as_deref(),
        dirs::config_dir().as_deref(),
        dirs::home_dir().as_deref(),
    )
}

/// Injectable variant of [`resolve_data_root`] so tests can exercise every
/// branch against temp directories without touching the process environment,
/// the real home directory, or the real platform config directory.
pub fn resolve_data_root_from(
    explicit: Option<&Path>,
    env_dir: Option<&OsStr>,
    config_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Paths::new(dir.to_path_buf()).map(|paths| paths.root);
    }
    if let Some(raw) = env_dir {
        let trimmed = raw.to_string_lossy();
        let trimmed = trimmed.trim();
        if !trimmed.is_empty() {
            return Paths::new(PathBuf::from(trimmed)).map(|paths| paths.root);
        }
    }
    if let Some(config_dir) = config_dir {
        let override_path = config_dir
            .join(DATA_DIR_OVERRIDE_SUBDIR)
            .join(DATA_DIR_OVERRIDE_FILE);
        if let Some(dir) = read_data_dir_override(&override_path) {
            return Ok(dir);
        }
    }
    default_data_root_from(home)
}

fn default_data_root_from(home: Option<&Path>) -> Result<PathBuf> {
    let home = home.ok_or_else(|| AppError::config("Cannot determine home directory"))?;
    Ok(home.join(DEFAULT_DATA_DIR_NAME))
}

#[derive(serde::Deserialize)]
struct DataDirOverrideFile {
    data_dir: String,
}

/// Read and validate the override file. Returns `None` when there is no
/// usable override: a missing/unreadable file is silent, while malformed
/// JSON or an invalid path is logged and skipped.
fn read_data_dir_override(path: &Path) -> Option<PathBuf> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(_) => return None,
    };
    let parsed = match serde_json::from_str::<DataDirOverrideFile>(&content) {
        Ok(parsed) => parsed,
        Err(err) => {
            log::warn!("Ignoring corrupted {}: {err}", path.display());
            return None;
        }
    };
    let dir = PathBuf::from(parsed.data_dir.trim());
    match Paths::new(dir) {
        Ok(paths) => Some(paths.root),
        Err(err) => {
            log::warn!(
                "Ignoring invalid data dir override in {}: {err}",
                path.display()
            );
            None
        }
    }
}

fn join_segments(base: &Path, segments: &[&str]) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(segments);
    path
}

#[cfg(target_os = "windows")]
fn platform_join(base: &Path, windows_segments: &[&str], _unix_segments: &[&str]) -> PathBuf {
    join_segments(base, windows_segments)
}

#[cfg(not(target_os = "windows"))]
fn platform_join(base: &Path, _windows_segments: &[&str], unix_segments: &[&str]) -> PathBuf {
    join_segments(base, unix_segments)
}

pub fn get_python_exe_path(python_dir: &Path) -> PathBuf {
    platform_join(python_dir, &["python.exe"], &["bin", "python3"])
}

pub fn get_node_exe_path(node_dir: &Path) -> PathBuf {
    platform_join(node_dir, &["node.exe"], &["bin", "node"])
}

pub fn get_npm_exe_path(node_dir: &Path) -> PathBuf {
    platform_join(node_dir, &["npm.cmd"], &["bin", "npm"])
}

pub fn get_npx_exe_path(node_dir: &Path) -> PathBuf {
    platform_join(node_dir, &["npx.cmd"], &["bin", "npx"])
}

pub fn get_node_bin_dir(node_dir: &Path) -> PathBuf {
    platform_join(node_dir, &[], &["bin"])
}

pub fn get_npm_prefix_bin_dir(npm_prefix: &Path) -> PathBuf {
    platform_join(npm_prefix, &[], &["bin"])
}

pub fn get_npm_prefix_modules_dir(npm_prefix: &Path) -> PathBuf {
    platform_join(npm_prefix, &["node_modules"], &["lib", "node_modules"])
}

pub fn get_venv_python(venv_dir: &Path) -> PathBuf {
    platform_join(venv_dir, &["Scripts", "python.exe"], &["bin", "python"])
}

pub fn get_uv_exe_path(uv_dir: &Path) -> PathBuf {
    platform_join(uv_dir, &["uv.exe"], &["uv"])
}

pub fn get_uvx_exe_path(uv_dir: &Path) -> PathBuf {
    platform_join(uv_dir, &["uvx.exe"], &["uvx"])
}

/// Atomic file write: write to a sibling temporary file, then rename over the target.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::io(format!("Path has no parent directory: {}", path.display())))?;
    fs::create_dir_all(parent).map_err(|e| AppError::io(e.to_string()))?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    fs::write(&tmp, bytes)
        .map_err(|e| AppError::io(format!("Failed to write {}: {e}", tmp.display())))?;
    if let Err(rename_err) = fs::rename(&tmp, path) {
        // On Windows, rename fails if the destination exists in some edge cases
        // (e.g. another reader has it open without share-delete). Retry briefly.
        let mut last_err = rename_err;
        for _ in 0..5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            match fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = e,
            }
        }
        let _ = fs::remove_file(&tmp);
        return Err(AppError::io(format!(
            "Failed to replace {}: {last_err}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)] // Tests panic on failed setup/assertions for clear diagnostics.
mod tests {
    use super::*;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn os(path: &Path) -> &OsStr {
        path.as_os_str()
    }

    fn write_override(config_dir: &Path, data_dir: &Path) -> PathBuf {
        let json = serde_json::json!({ "data_dir": data_dir }).to_string();
        write_override_raw(config_dir, &json)
    }

    fn write_override_raw(config_dir: &Path, content: &str) -> PathBuf {
        let dir = config_dir.join(DATA_DIR_OVERRIDE_SUBDIR);
        fs::create_dir_all(&dir).expect("create override dir");
        let path = dir.join(DATA_DIR_OVERRIDE_FILE);
        fs::write(&path, content).expect("write override file");
        path
    }

    fn resolve(
        explicit: Option<&Path>,
        env: Option<&OsStr>,
        config_dir: Option<&Path>,
        home: Option<&Path>,
    ) -> Result<PathBuf> {
        resolve_data_root_from(explicit, env, config_dir, home)
    }

    #[test]
    fn explicit_override_wins_over_env_override_file_and_default() {
        let home = tempdir();
        let config = tempdir();
        let env_dir = home.path().join("env-dir");
        write_override(config.path(), &home.path().join("from-file"));
        let explicit = home.path().join("explicit");
        let resolved = resolve(
            Some(&explicit),
            Some(os(&env_dir)),
            Some(config.path()),
            Some(home.path()),
        )
        .expect("resolve");
        assert_eq!(resolved, explicit);
    }

    #[test]
    fn env_is_used_when_no_explicit_override() {
        let home = tempdir();
        let env_dir = home.path().join("env-dir");
        fs::create_dir_all(&env_dir).expect("create env dir");
        // Surrounding whitespace must be trimmed.
        let padded = format!("  {}  ", env_dir.display());
        let resolved = resolve(
            None,
            Some(OsStr::new(&padded)),
            Some(home.path()),
            Some(home.path()),
        )
        .expect("resolve");
        assert_eq!(resolved, env_dir);
    }

    #[test]
    fn env_whitespace_only_falls_through_to_default() {
        let home = tempdir();
        let resolved =
            resolve(None, Some(OsStr::new("   ")), None, Some(home.path())).expect("resolve");
        assert_eq!(resolved, home.path().join(DEFAULT_DATA_DIR_NAME));
    }

    #[test]
    fn override_file_is_used_when_no_explicit_or_env() {
        let home = tempdir();
        let config = tempdir();
        let from_file = home.path().join("from-file");
        write_override(config.path(), &from_file);
        let resolved =
            resolve(None, None, Some(config.path()), Some(home.path())).expect("resolve");
        assert_eq!(resolved, from_file);
    }

    #[test]
    fn falls_back_to_default_when_no_override_sources_exist() {
        let home = tempdir();
        let resolved = resolve(None, None, None, Some(home.path())).expect("resolve");
        assert_eq!(resolved, home.path().join(DEFAULT_DATA_DIR_NAME));
    }

    #[test]
    fn missing_override_file_falls_back_to_default() {
        let home = tempdir();
        let config = tempdir();
        let resolved =
            resolve(None, None, Some(config.path()), Some(home.path())).expect("resolve");
        assert_eq!(resolved, home.path().join(DEFAULT_DATA_DIR_NAME));
    }

    #[test]
    fn corrupted_override_file_falls_back_to_default() {
        let home = tempdir();
        let config = tempdir();
        write_override_raw(config.path(), "{ not valid json");
        let resolved =
            resolve(None, None, Some(config.path()), Some(home.path())).expect("resolve");
        assert_eq!(resolved, home.path().join(DEFAULT_DATA_DIR_NAME));
    }

    #[test]
    fn relative_override_path_falls_back_to_default() {
        let home = tempdir();
        let config = tempdir();
        write_override_raw(config.path(), r#"{"data_dir": "relative/path"}"#);
        let resolved =
            resolve(None, None, Some(config.path()), Some(home.path())).expect("resolve");
        assert_eq!(resolved, home.path().join(DEFAULT_DATA_DIR_NAME));
    }

    #[test]
    fn empty_override_path_falls_back_to_default() {
        let home = tempdir();
        let config = tempdir();
        write_override_raw(config.path(), r#"{"data_dir": "   "}"#);
        let resolved =
            resolve(None, None, Some(config.path()), Some(home.path())).expect("resolve");
        assert_eq!(resolved, home.path().join(DEFAULT_DATA_DIR_NAME));
    }

    #[test]
    fn override_file_pointing_at_a_file_falls_back_to_default() {
        let home = tempdir();
        let config = tempdir();
        let blocking_file = home.path().join("a-file");
        fs::write(&blocking_file, b"x").expect("write blocking file");
        write_override(config.path(), &blocking_file);
        let resolved =
            resolve(None, None, Some(config.path()), Some(home.path())).expect("resolve");
        assert_eq!(resolved, home.path().join(DEFAULT_DATA_DIR_NAME));
    }

    #[test]
    fn env_wins_over_override_file() {
        let home = tempdir();
        let config = tempdir();
        let env_dir = home.path().join("env-dir");
        write_override(config.path(), &home.path().join("from-file"));
        let resolved = resolve(
            None,
            Some(os(&env_dir)),
            Some(config.path()),
            Some(home.path()),
        )
        .expect("resolve");
        assert_eq!(resolved, env_dir);
    }

    #[test]
    fn relative_explicit_override_is_an_error() {
        let home = tempdir();
        let err = resolve(Some(Path::new("relative")), None, None, Some(home.path()))
            .expect_err("relative explicit must fail");
        assert_eq!(err.kind(), crate::error::ErrorKind::Config);
    }

    #[test]
    fn relative_env_override_is_an_error() {
        let home = tempdir();
        let err = resolve(None, Some(OsStr::new("relative")), None, Some(home.path()))
            .expect_err("relative env must fail");
        assert_eq!(err.kind(), crate::error::ErrorKind::Config);
    }

    #[test]
    fn missing_home_is_an_error() {
        let err = resolve(None, None, None, None).expect_err("missing home must fail");
        assert_eq!(err.kind(), crate::error::ErrorKind::Config);
    }

    #[test]
    fn default_data_root_uses_launcher_default_name() {
        let home = tempdir();
        let resolved = default_data_root_from(Some(home.path())).expect("default root");
        assert_eq!(resolved, home.path().join(".astrbot_launcher"));
    }

    #[test]
    fn paths_resolve_accepts_explicit_override() {
        let dir = tempdir();
        let explicit = dir.path().join("data");
        let paths = Paths::resolve(Some(&explicit)).expect("resolve");
        assert_eq!(paths.root(), explicit);
    }
}
