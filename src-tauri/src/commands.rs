//! Tauri command surface backed by `astr_cli_lib`.
//!
//! Commands are thin async adapters: cross-process coordination and domain
//! logic live in `astr_cli_lib::ops` / `astr_cli_lib::config` / `astr_cli_lib::backup`.

pub mod backup_cmds;
pub mod component_cmds;
pub mod config_cmds;
pub mod instance_cmds;
pub mod version_cmds;

use astr_cli_lib::config::AppConfig;
use astr_cli_lib::context::AppContext;
use astr_cli_lib::daemon::autostart::DaemonAutostart;
use astr_cli_lib::daemon::launcher::DaemonLauncher;
use astr_cli_lib::paths::Paths;
use tauri::State;

use crate::desktop_prefs::{DesktopPrefs, ThemePreference};
use crate::error::Result;
pub use crate::state::AppState;
use crate::state::launcher_config_dir;

/// GUI-facing projection of the shared CLI/daemon config plus desktop-only
/// preferences, flattened so the frontend receives a single `AppConfig`
/// object. Only the fields the GUI actually reads or writes are listed —
/// backend-only tuning knobs (startup/shutdown timeouts, log rotation) stay
/// out of the payload entirely.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AppConfigView {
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
    pub ignore_external_path: bool,
    pub use_short_instance_id: bool,
    pub lock_check_extension_whitelist: bool,
    pub close_to_tray: bool,
    pub autostart_minimize_to_tray: bool,
    pub persist_instance_state: bool,
    pub theme_preference: ThemePreference,
    pub daemon_autostart: bool,
}

pub fn build_config_view(state: &AppState, shared: AppConfig) -> AppConfigView {
    let prefs = state
        .desktop_prefs
        .read()
        .map(|p| p.clone())
        .unwrap_or_default();
    let daemon_autostart = query_daemon_autostart(state);
    AppConfigView::from_parts(shared, prefs, daemon_autostart)
}

impl AppConfigView {
    pub fn from_parts(shared: AppConfig, prefs: DesktopPrefs, daemon_autostart: bool) -> Self {
        Self {
            mainland_acceleration: shared.mainland_acceleration,
            github_proxy: shared.github_proxy,
            proxy_url: shared.proxy_url,
            proxy_port: shared.proxy_port,
            proxy_username: shared.proxy_username,
            proxy_password: shared.proxy_password,
            pypi_mirror: shared.pypi_mirror,
            nodejs_mirror: shared.nodejs_mirror,
            npm_registry: shared.npm_registry,
            check_instance_update: shared.check_instance_update,
            ignore_external_path: shared.ignore_external_path,
            use_short_instance_id: shared.use_short_instance_id,
            lock_check_extension_whitelist: shared.lock_check_extension_whitelist,
            close_to_tray: prefs.close_to_tray,
            autostart_minimize_to_tray: prefs.autostart_minimize_to_tray,
            persist_instance_state: prefs.persist_instance_state,
            theme_preference: prefs.theme_preference,
            daemon_autostart,
        }
    }
}

pub fn daemon_autostart_for(launcher: DaemonLauncher, paths: &Paths) -> Result<DaemonAutostart> {
    let helper_dir = launcher_config_dir().unwrap_or_else(|| paths.root().join("run"));
    DaemonAutostart::new(launcher, paths, helper_dir).map_err(Into::into)
}

fn query_daemon_autostart(state: &AppState) -> bool {
    let Ok(ctx) = state.ctx.try_read() else {
        return false;
    };
    let Ok(auto) = daemon_autostart_for(ctx.launcher.clone(), &ctx.paths) else {
        return false;
    };
    auto.is_enabled().unwrap_or(false)
}

#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> Result<AppConfigView> {
    let shared = if let Ok(mut guard) = state.ctx.try_write() {
        guard.reload_config_if_changed()?;
        guard.config.clone()
    } else {
        state.ctx.read().await.config.clone()
    };
    Ok(build_config_view(&state, shared))
}

#[tauri::command]
pub fn get_data_dir(state: State<'_, AppState>) -> String {
    state.data_dir().display().to_string()
}

/// Snapshot the shared context, first picking up `config.toml` edits made by
/// other processes (CLI invocations share the file with the GUI). Only a
/// brief write lock is taken; callers work on the returned clone and never
/// hold the shared lock across long awaits.
pub(crate) async fn refreshed_ctx(state: &AppState) -> Result<AppContext> {
    let mut guard = state.ctx.write().await;
    guard.reload_config_if_changed()?;
    Ok(guard.clone())
}
