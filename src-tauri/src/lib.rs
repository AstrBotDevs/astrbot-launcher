mod commands;
mod desktop_prefs;
mod error;
mod events;
mod install_link;
mod log_follower;
#[cfg(target_os = "macos")]
mod macos_window;
mod setup;
mod state;
mod tray;
mod webui_bridge;

use tauri::Manager as _;
use tauri_plugin_log::{Target, TargetKind, fern};

pub use error::{AppError, ErrorKind, Result};

pub(crate) const MIN_WINDOW_WIDTH: u32 = 1000;
pub(crate) const MIN_WINDOW_HEIGHT: u32 = 680;

fn validate_window_state() {
    let state_path = match state::launcher_config_dir() {
        Some(d) => d.join(".window-state.json"),
        None => return,
    };

    let content = match std::fs::read_to_string(&state_path) {
        Ok(c) => c,
        Err(_) => return,
    };

    let mut value: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return,
    };

    let mut modified = false;

    if let Some(main) = value.get_mut("main") {
        if let Some(width) = main.get("width").and_then(|v| v.as_u64())
            && width < MIN_WINDOW_WIDTH as u64
        {
            main["width"] = serde_json::json!(MIN_WINDOW_WIDTH);
            modified = true;
        }
        if let Some(height) = main.get("height").and_then(|v| v.as_u64())
            && height < MIN_WINDOW_HEIGHT as u64
        {
            main["height"] = serde_json::json!(MIN_WINDOW_HEIGHT);
            modified = true;
        }
    }

    if modified && let Ok(json) = serde_json::to_string_pretty(&value) {
        let _ = std::fs::write(&state_path, json);
    }
}

/// Shows and focuses the main window, recreating it if it was destroyed.
///
/// On macOS the process keeps running after the main window is closed
/// (when `close_to_tray` is disabled), so the window may no longer exist
/// when the app is re-activated.
fn show_or_recreate_main_window(app_handle: &tauri::AppHandle) {
    if let Some(window) = app_handle.get_webview_window("main") {
        #[cfg(not(target_os = "macos"))]
        let _ = window.unminimize();
        show_main_window(&window);
        return;
    }

    if let Err(e) = recreate_main_window(app_handle) {
        log::error!("Failed to recreate main window: {}", e);
    }
}

fn show_main_window(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let window_to_show = window.clone();
        let _ = window.run_on_main_thread(move || {
            macos_window::cancel_pending_hide();
            let _ = window_to_show.unminimize();
            let _ = window_to_show.show();
            let _ = window_to_show.set_focus();
        });
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn recreate_main_window(app_handle: &tauri::AppHandle) -> tauri::Result<()> {
    let window_config = app_handle
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .cloned()
        .unwrap_or_default();

    let window = tauri::WebviewWindowBuilder::from_config(app_handle, &window_config)?.build()?;
    setup::configure_main_window(&window);
    show_main_window(&window);
    Ok(())
}

fn init_app_state(app_handle: &tauri::AppHandle) -> Result<state::AppState> {
    let data_dir = state::resolve_data_dir()?;
    let paths = astr_cli_lib::paths::Paths::new(data_dir.clone())?;
    // Migrate any legacy v0.3.x launcher data strictly BEFORE creating dirs,
    // building an AppContext, or spawning the daemon.
    let report = astr_cli_lib::migration::import_launcher_data(&paths)?;
    // The report is a one-time notice: it pops on the launch that performed
    // the import (or hit a failure). Later launches must not re-open it.
    let notify = match report.status {
        astr_cli_lib::migration::ImportStatus::Imported
        | astr_cli_lib::migration::ImportStatus::Failed => Some(report),
        astr_cli_lib::migration::ImportStatus::AlreadyImported => None,
    };
    let ctx = state::build_app_context(app_handle, &data_dir)?;
    Ok(state::AppState::new(ctx, notify))
}

#[tauri::command]
fn take_launcher_import_report(
    state: tauri::State<'_, state::AppState>,
) -> Option<astr_cli_lib::migration::LauncherImportReport> {
    state
        .import_report
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
}

#[allow(clippy::expect_used)]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // SAFETY: these variables must be set before WebKitGTK/GDK initialize, and
    // `run()` executes on the main thread before the Tauri runtime spawns any
    // worker threads, so no other thread can observe or race the mutation.
    #[cfg(target_os = "linux")]
    unsafe {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        std::env::set_var("GDK_BACKEND", "x11");
    }

    #[cfg(target_os = "windows")]
    {
        // Ensure any autostart helper console window is hidden before setup.
        astr_cli_lib::daemon::autostart::hide_console_window();
    }

    validate_window_state();

    let dispatch = tauri_plugin_log::fern::Dispatch::new().chain(
        tauri_plugin_log::fern::Output::call(|record| {
            setup::push_system_log(
                &record.level().to_string().to_lowercase(),
                record.args().to_string(),
            );
        }),
    );

    tauri::Builder::default()
        .manage(install_link::InstallLinkState::default())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_or_recreate_main_window(app);
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .arg("--autostart")
                .build(),
        )
        .plugin(tauri_plugin_window_state::Builder::new().build())
        .plugin(
            tauri_plugin_log::Builder::new()
                .targets([
                    Target::new(TargetKind::Stdout),
                    Target::new(TargetKind::LogDir {
                        file_name: Some("astrbot-launcher".to_string()),
                    }),
                    Target::new(TargetKind::Dispatch(dispatch)),
                ])
                .level(log::LevelFilter::Debug)
                .with_colors(fern::colors::ColoredLevelConfig::default())
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(webui_bridge::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let app_state = init_app_state(app.handle()).map_err(|e| {
                let msg = format!("Failed to initialize application state: {e}");
                log::error!("{msg}");
                Box::<dyn std::error::Error>::from(msg)
            })?;
            app.manage(app_state);
            setup::on_setup(app)
        })
        .on_window_event(|window, event| {
            #[cfg(target_os = "macos")]
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                macos_window::cancel_pending_hide();
            }

            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let close_to_tray = window
                    .app_handle()
                    .try_state::<state::AppState>()
                    .is_none_or(|s| s.close_to_tray());
                if close_to_tray {
                    api.prevent_close();
                    #[cfg(target_os = "macos")]
                    if window.label() == "main" {
                        macos_window::hide(window);
                        return;
                    }
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            install_link::take_plugin_install_request,
            take_launcher_import_report,
            // Per-resource queries
            commands::instance_cmds::list_instances,
            commands::version_cmds::list_versions,
            commands::backup_cmds::list_backups,
            commands::component_cmds::get_components,
            commands::get_config,
            commands::get_data_dir,
            // Config
            commands::config_cmds::save_github_proxy,
            commands::config_cmds::save_proxy,
            commands::config_cmds::save_pypi_mirror,
            commands::config_cmds::save_nodejs_mirror,
            commands::config_cmds::save_npm_registry,
            commands::config_cmds::save_close_to_tray,
            commands::config_cmds::save_autostart_minimize_to_tray,
            commands::config_cmds::save_check_instance_update,
            commands::config_cmds::save_persist_instance_state,
            commands::config_cmds::save_ignore_external_path,
            commands::config_cmds::save_use_short_instance_id,
            commands::config_cmds::save_lock_check_extension_whitelist,
            commands::config_cmds::save_theme_preference,
            commands::config_cmds::save_mainland_acceleration,
            commands::config_cmds::is_macos,
            commands::config_cmds::set_daemon_autostart,
            // Data Directory
            commands::config_cmds::set_data_dir,
            commands::config_cmds::open_folder,
            commands::config_cmds::request_app_exit,
            commands::config_cmds::prepare_for_update,
            commands::version_cmds::compare_versions,
            commands::config_cmds::recover_daemon_after_update,
            // Components
            commands::component_cmds::install_component,
            commands::component_cmds::reinstall_component,
            commands::component_cmds::uninstall_component,
            // GitHub
            commands::version_cmds::fetch_releases,
            commands::version_cmds::fetch_launcher_release_notes,
            // Version Management
            commands::version_cmds::install_version,
            commands::version_cmds::uninstall_version,
            // Troubleshooting
            commands::instance_cmds::check_lock,
            commands::instance_cmds::clear_instance_data,
            commands::instance_cmds::clear_instance_venv,
            commands::instance_cmds::clear_pycache,
            commands::component_cmds::clear_uv_cache,
            commands::instance_cmds::repair_instance,
            commands::instance_cmds::rebuild_instance_manifest,
            // Instance Management
            commands::instance_cmds::open_instance_core_folder,
            commands::instance_cmds::create_instance,
            commands::instance_cmds::delete_instance,
            commands::instance_cmds::update_instance,
            commands::instance_cmds::start_instance,
            commands::instance_cmds::stop_instance,
            commands::instance_cmds::restart_instance,
            commands::instance_cmds::get_instance_webui_session,
            commands::instance_cmds::get_instance_logs,
            // Backup
            commands::backup_cmds::create_backup,
            commands::backup_cmds::restore_backup,
            commands::backup_cmds::delete_backup,
            commands::backup_cmds::prepare_instance_webui,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(move |app_handle, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = &event {
                show_or_recreate_main_window(app_handle);
            }

            if matches!(event, tauri::RunEvent::Exit) {
                // Background instances are owned by the detached `astr` daemon
                // and intentionally keep running when the GUI exits.
                log_follower::shutdown_shell_tasks(app_handle);
                log::info!("Launcher GUI exiting; daemon and managed instances remain running");
            }
        });
}
