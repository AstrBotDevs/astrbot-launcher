use std::time::Duration;

use astr_cli_lib::config::AppConfig;
use astr_cli_lib::daemon::stop_daemon;
use astr_cli_lib::github::build_api_url;
use astr_cli_lib::network::MAINLAND_ASTRBOT_DOWNLOAD_PROXY;
use astr_cli_lib::network::index_url::{normalize_default_index, wrap_with_proxy};
use astr_cli_lib::network::net::{build_http_client_with_proxy, check_url};
use astr_cli_lib::network::proxy::{
    DEFAULT_NO_PROXY_VALUE, ProxyFields, ProxySource, build_single_url_proxy_settings,
};
use astr_cli_lib::ops::busy_instance_ids;
use astr_cli_lib::paths::Paths;
use tauri::{AppHandle, State};
use tauri_plugin_opener::open_path;

use crate::commands::{AppConfigView, build_config_view, daemon_autostart_for};
use crate::desktop_prefs::{DesktopPrefs, ThemePreference, save_desktop_prefs};
use crate::error::{AppError, Result};
use crate::state::{AppState, default_data_dir, persist_data_dir_override, validate_data_dir};

#[derive(Debug, Clone, serde::Serialize)]
pub struct DataDirChangeResult {
    pub old_dir: String,
    pub new_dir: String,
}

#[tauri::command]
pub fn is_macos() -> bool {
    cfg!(target_os = "macos")
}

/// Locked cross-process update of `config.toml`, followed by refreshing the
/// in-memory `AppContext` when no long-running command holds a read guard.
async fn update_shared_config<F>(state: &AppState, mutate: F) -> Result<()>
where
    F: FnOnce(&mut AppConfig) + Send + 'static,
{
    let paths = state.ctx.read().await.paths.clone();
    tokio::task::spawn_blocking(move || {
        AppConfig::update(&paths, |cfg| {
            mutate(cfg);
            Ok(())
        })
    })
    .await
    .map_err(|e| AppError::process(format!("Save config task failed: {e}")))??;

    if let Ok(mut guard) = state.ctx.try_write() {
        guard.reload_config_if_changed()?;
    }
    Ok(())
}

fn update_desktop_prefs<F>(state: &AppState, mutate: F) -> Result<()>
where
    F: FnOnce(&mut DesktopPrefs),
{
    let mut prefs = state
        .desktop_prefs
        .write()
        .map_err(|_| AppError::config("Desktop preferences lock poisoned"))?;
    mutate(&mut prefs);
    save_desktop_prefs(state.data_dir(), &prefs)?;
    Ok(())
}

#[tauri::command]
pub async fn save_github_proxy(state: State<'_, AppState>, github_proxy: String) -> Result<()> {
    let client = state.ctx.read().await.client.clone();
    check_url(&client, &build_api_url(&github_proxy)).await?;
    update_shared_config(&state, move |cfg| {
        cfg.github_proxy = github_proxy;
    })
    .await
}

#[tauri::command]
pub async fn save_proxy(
    state: State<'_, AppState>,
    proxy_url: String,
    proxy_port: String,
    proxy_username: String,
    proxy_password: String,
) -> Result<()> {
    let fields = ProxyFields::new(proxy_url, proxy_port, proxy_username, proxy_password);
    let settings = build_single_url_proxy_settings(
        ProxySource::AppConfig,
        &fields,
        Some(DEFAULT_NO_PROXY_VALUE.to_string()),
    )?;
    let test_client = build_http_client_with_proxy(settings)?;
    if !fields.url.is_empty()
        && check_url(&test_client, "https://cloudflare.com/cdn-cgi/trace")
            .await
            .is_err()
        && check_url(&test_client, "https://baidu.com").await.is_err()
    {
        return Err(AppError::network(
            "代理配置错误，无法连接 cloudflare.com 或 baidu.com",
        ));
    }

    update_shared_config(&state, move |cfg| {
        cfg.proxy_url = fields.url;
        cfg.proxy_port = fields.port;
        cfg.proxy_username = fields.username;
        cfg.proxy_password = fields.password;
    })
    .await
}

#[tauri::command]
pub async fn save_pypi_mirror(state: State<'_, AppState>, pypi_mirror: String) -> Result<()> {
    let trimmed = pypi_mirror.trim();
    let normalized = if trimmed.is_empty() {
        String::new()
    } else {
        let normalized_default = normalize_default_index(trimmed);
        let client = state.ctx.read().await.client.clone();
        check_url(&client, &format!("{normalized_default}/")).await?;
        normalized_default
    };
    update_shared_config(&state, move |cfg| {
        cfg.pypi_mirror = normalized;
    })
    .await
}

macro_rules! shared_field_command {
    ($name:ident, $param:ident : $ty:ty, $field:ident) => {
        #[tauri::command]
        pub async fn $name(state: State<'_, AppState>, $param: $ty) -> Result<()> {
            update_shared_config(&state, move |cfg| {
                cfg.$field = $param;
            })
            .await
        }
    };
}

shared_field_command!(save_nodejs_mirror, nodejs_mirror: String, nodejs_mirror);
shared_field_command!(save_npm_registry, npm_registry: String, npm_registry);
shared_field_command!(
    save_mainland_acceleration,
    mainland_acceleration: bool,
    mainland_acceleration
);
shared_field_command!(
    save_check_instance_update,
    check_instance_update: bool,
    check_instance_update
);
shared_field_command!(
    save_use_short_instance_id,
    use_short_instance_id: bool,
    use_short_instance_id
);
shared_field_command!(
    save_ignore_external_path,
    ignore_external_path: bool,
    ignore_external_path
);
shared_field_command!(
    save_lock_check_extension_whitelist,
    lock_check_extension_whitelist: bool,
    lock_check_extension_whitelist
);

macro_rules! desktop_pref_command {
    ($name:ident, $param:ident : $ty:ty, $field:ident) => {
        #[tauri::command]
        pub fn $name(state: State<'_, AppState>, $param: $ty) -> Result<()> {
            update_desktop_prefs(&state, |prefs| {
                prefs.$field = $param;
            })
        }
    };
}

desktop_pref_command!(save_close_to_tray, close_to_tray: bool, close_to_tray);
desktop_pref_command!(
    save_autostart_minimize_to_tray,
    autostart_minimize_to_tray: bool,
    autostart_minimize_to_tray
);
desktop_pref_command!(
    save_persist_instance_state,
    persist_instance_state: bool,
    persist_instance_state
);
desktop_pref_command!(
    save_theme_preference,
    theme_preference: ThemePreference,
    theme_preference
);

#[tauri::command]
pub async fn set_daemon_autostart(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<AppConfigView> {
    let (launcher, paths) = {
        let ctx = state.ctx.read().await;
        (ctx.launcher.clone(), ctx.paths.clone())
    };
    let auto = daemon_autostart_for(launcher, &paths)?;
    tokio::task::spawn_blocking(move || {
        if enabled {
            auto.enable()
        } else {
            auto.disable()
        }
    })
    .await
    .map_err(|e| AppError::process(format!("Autostart update failed: {e}")))??;
    let shared = state.ctx.read().await.config.clone();
    Ok(build_config_view(&state, shared))
}

/// Switch the launcher's data directory.
///
/// This only redirects the launcher; it does not move instance data between
/// directories. Ordering matters for failure recovery: validate first, then
/// stop the old directory's daemon, sync the autostart entry, and only then
/// persist the override — so a failure before the final step leaves the
/// previous configuration fully usable.
#[tauri::command]
pub async fn set_data_dir(
    state: State<'_, AppState>,
    new_dir: String,
) -> Result<DataDirChangeResult> {
    let (old_paths, old_dir, busy) = {
        let ctx = state.ctx.read().await;
        (
            ctx.paths.clone(),
            state.data_dir().to_path_buf(),
            busy_instance_ids(&ctx).await?,
        )
    };
    if !busy.is_empty() {
        return Err(AppError::other(format!(
            "请先停止所有运行中的实例，再更改数据目录（运行中：{}）",
            busy.join("、")
        )));
    }

    let trimmed = new_dir.trim();
    let new_path = if trimmed.is_empty() {
        default_data_dir()?
    } else {
        let path = std::path::PathBuf::from(trimmed);
        validate_data_dir(&path)?;
        path
    };

    let canonical_new = std::fs::canonicalize(&new_path).unwrap_or_else(|_| new_path.clone());
    let canonical_old = std::fs::canonicalize(&old_dir).unwrap_or_else(|_| old_dir.clone());
    if canonical_new == canonical_old {
        return Err(AppError::other("新数据目录与当前数据目录相同"));
    }

    tokio::task::spawn_blocking({
        let target = new_path.clone();
        move || {
            let paths = Paths::new(target)?;
            paths.ensure_dirs()?;
            paths.probe_writable()
        }
    })
    .await
    .map_err(|e| AppError::process(format!("Probe data dir failed: {e}")))??;

    // Stop the old directory's daemon before the switch becomes durable;
    // leaving it running would split old/new directories into two
    // independently running universes after the launcher restarts.
    stop_daemon(&old_paths, Duration::from_secs(15))
        .await
        .map_err(|e| AppError::other(format!("停止旧数据目录的守护进程失败：{e}")))?;

    // Keep the login autostart entry pointing at the live data directory.
    let autostart_enabled = {
        let auto = daemon_autostart_for(state.ctx.read().await.launcher.clone(), &old_paths)?;
        tokio::task::spawn_blocking(move || auto.is_enabled())
            .await
            .map_err(|e| AppError::process(format!("Autostart query failed: {e}")))??
    };
    if autostart_enabled {
        let new_paths = Paths::new(new_path.clone())?;
        let auto = daemon_autostart_for(state.ctx.read().await.launcher.clone(), &new_paths)?;
        tokio::task::spawn_blocking(move || auto.enable())
            .await
            .map_err(|e| AppError::process(format!("Autostart update failed: {e}")))??;
    }

    persist_data_dir_override(if trimmed.is_empty() {
        None
    } else {
        Some(&new_path)
    })?;

    Ok(DataDirChangeResult {
        old_dir: old_dir.display().to_string(),
        new_dir: new_path.display().to_string(),
    })
}

/// Reserve startup before stopping services. Keep the locks through installation.
#[tauri::command]
pub async fn prepare_for_update(state: State<'_, AppState>) -> Result<()> {
    let mut hold = state
        .update_hold
        .try_lock()
        .map_err(|_| AppError::other("正在准备更新"))?;
    if hold.is_some() {
        return Err(AppError::other("正在安装更新"));
    }
    let paths = state.ctx.read().await.paths.clone();
    *hold = Some(astr_cli_lib::daemon::prepare_update(&paths).await?);
    drop(hold);
    Ok(())
}

#[tauri::command]
pub async fn recover_daemon_after_update(state: State<'_, AppState>) -> Result<()> {
    let was_running = state
        .update_hold
        .lock()
        .await
        .take()
        .is_some_and(|hold| hold.was_running);
    if was_running {
        let ctx = state.ctx.read().await.clone();
        astr_cli_lib::ops::ensure_daemon_started(&ctx).await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn request_app_exit(app_handle: AppHandle) -> Result<()> {
    app_handle.exit(0);
    Ok(())
}

#[tauri::command]
pub async fn open_folder(path: String) -> Result<()> {
    let target = std::path::PathBuf::from(path);
    let dir = if target.is_file() {
        target
            .parent()
            .ok_or_else(|| AppError::other("无法确定文件所在目录"))?
    } else if target.is_dir() {
        target.as_path()
    } else {
        return Err(AppError::other("目标文件夹不存在"));
    };
    open_path(dir, None::<&str>).map_err(|e| AppError::io(e.to_string()))
}

pub(crate) fn launcher_release_notes_url(
    mainland: bool,
    github_proxy: &str,
    version: &str,
) -> String {
    let raw = format!(
        "https://api.github.com/repos/AstrBotDevs/astrbot-launcher/releases/tags/v{version}"
    );
    if mainland {
        wrap_with_proxy(MAINLAND_ASTRBOT_DOWNLOAD_PROXY, &raw)
    } else {
        wrap_with_proxy(github_proxy, &raw)
    }
}
