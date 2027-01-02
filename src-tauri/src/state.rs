//! Shared Tauri application state and startup path resolution.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use astr_cli_lib::context::AppContext;
use astr_cli_lib::daemon::UpdateHold;
use astr_cli_lib::daemon::launcher::DaemonLauncher;
use astr_cli_lib::migration::LauncherImportReport;
use astr_cli_lib::paths::{DATA_DIR_OVERRIDE_FILE, DATA_DIR_OVERRIDE_SUBDIR, Paths};

use crate::desktop_prefs::{DesktopPrefs, load_desktop_prefs};
use crate::error::{AppError, Result};
use crate::events::AppHandleEventSink;

pub struct AppState {
    pub data_dir: PathBuf,
    pub ctx: tokio::sync::RwLock<AppContext>,
    pub desktop_prefs: RwLock<DesktopPrefs>,
    pub import_report: std::sync::Mutex<Option<LauncherImportReport>>,
    /// Holds the cross-process `daemon-spawn` lock between `prepare_for_update`
    /// and process relaunch so no other client can respawn the stale daemon
    /// while the updater replaces the binaries.
    pub update_hold: tokio::sync::Mutex<Option<UpdateHold>>,
}

impl AppState {
    pub fn new(ctx: AppContext, import_report: Option<LauncherImportReport>) -> Self {
        let data_dir = ctx.paths.root().to_path_buf();
        let desktop_prefs = load_desktop_prefs(&data_dir);
        Self {
            data_dir,
            ctx: tokio::sync::RwLock::new(ctx),
            desktop_prefs: RwLock::new(desktop_prefs),
            import_report: std::sync::Mutex::new(import_report),
            update_hold: tokio::sync::Mutex::new(None),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn close_to_tray(&self) -> bool {
        self.desktop_prefs
            .read()
            .map(|prefs| prefs.close_to_tray)
            .unwrap_or(true)
    }

    pub fn autostart_minimize_to_tray(&self) -> bool {
        self.desktop_prefs
            .read()
            .map(|prefs| prefs.autostart_minimize_to_tray)
            .unwrap_or(false)
    }
}

pub fn launcher_config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join(DATA_DIR_OVERRIDE_SUBDIR))
}

/// The unified default data root (`~/.astrbot_launcher`), shared with the CLI.
pub fn default_data_dir() -> Result<PathBuf> {
    Ok(Paths::default_dir()?.root().to_path_buf())
}

pub fn validate_data_dir(dir: &Path) -> Result<()> {
    if dir.as_os_str().is_empty() {
        return Err(AppError::other("数据目录不能为空"));
    }
    if !dir.is_absolute() {
        return Err(AppError::other("数据目录必须是绝对路径"));
    }
    if dir.is_file() {
        return Err(AppError::other(
            "目标路径已存在且是一个文件，请选择一个文件夹",
        ));
    }
    Ok(())
}

/// Pure resolution of the shared data root following the unified rule:
/// explicit override > `ASTR_DATA_DIR` env > `.data-dir.json` override >
/// `~/.astrbot_launcher`. Delegates to `astr_cli_lib::paths` so the CLI, the
/// launcher, and the daemon always resolve the same data universe. Never
/// touches any global cache or database.
pub fn resolve_data_dir() -> Result<PathBuf> {
    Ok(astr_cli_lib::paths::resolve_data_root(None)?)
}

pub fn persist_data_dir_override(new_dir: Option<&Path>) -> Result<()> {
    let config_dir = launcher_config_dir()
        .ok_or_else(|| AppError::config("无法确定应用配置目录，请检查操作系统环境后重试"))?;
    let override_path = config_dir.join(DATA_DIR_OVERRIDE_FILE);
    match new_dir {
        Some(dir) => {
            validate_data_dir(dir)?;
            fs::create_dir_all(&config_dir)?;
            let payload = serde_json::json!({ "data_dir": dir.to_string_lossy() });
            astr_cli_lib::paths::write_atomic(&override_path, payload.to_string().as_bytes())?;
        }
        None => match fs::remove_file(&override_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(AppError::io(e.to_string())),
        },
    }
    Ok(())
}

/// Locate the bundled `astr` sidecar next to the GUI executable (with a dev
/// fallback to Cargo's target directory) and build a `DaemonLauncher`.
pub fn resolve_astr_launcher() -> Result<DaemonLauncher> {
    let current = std::env::current_exe()
        .map_err(|e| AppError::daemon_unavailable(format!("Cannot resolve current exe: {e}")))?;
    let bin_name = if cfg!(target_os = "windows") {
        "astr.exe"
    } else {
        "astr"
    };

    if let Some(dir) = current.parent() {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return DaemonLauncher::new(candidate).map_err(Into::into);
        }
        // macOS `.app/Contents/MacOS/` in dev may sit alongside `target/<profile>`.
        if let Some(found) = find_in_ancestors(dir, bin_name) {
            return DaemonLauncher::new(found).map_err(Into::into);
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for profile in ["debug", "release"] {
        let candidate = manifest_dir.join("target").join(profile).join(bin_name);
        if candidate.is_file() {
            return DaemonLauncher::new(candidate).map_err(Into::into);
        }
    }

    Err(AppError::daemon_unavailable(format!(
        "Bundled '{bin_name}' sidecar was not found next to {}",
        current.display()
    )))
}

fn find_in_ancestors(start: &Path, bin_name: &str) -> Option<PathBuf> {
    for ancestor in start.ancestors().take(5) {
        let candidate = ancestor.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn build_app_context(app_handle: &tauri::AppHandle, data_dir: &Path) -> Result<AppContext> {
    let paths = Paths::new(data_dir.to_path_buf())?;
    paths.ensure_dirs()?;
    paths.probe_writable()?;
    let config = astr_cli_lib::config::AppConfig::load(&paths)?;
    let sink = std::sync::Arc::new(AppHandleEventSink::new(app_handle));
    let launcher = resolve_astr_launcher()?;
    AppContext::with_launcher(paths, config, sink, launcher).map_err(Into::into)
}
