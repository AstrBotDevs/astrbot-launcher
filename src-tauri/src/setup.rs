use std::sync::OnceLock;

use tauri::Manager as _;
#[cfg(target_os = "linux")]
use webkit2gtk::{HardwareAccelerationPolicy, SettingsExt as _, WebViewExt as _};

use crate::commands::AppState;
use crate::events::{LOG_ENTRY_EVENT, LogEntryPayload};
use crate::log_follower;
use crate::tray;

fn system_log_bus() -> &'static tokio::sync::broadcast::Sender<LogEntryPayload> {
    static BUS: OnceLock<tokio::sync::broadcast::Sender<LogEntryPayload>> = OnceLock::new();
    BUS.get_or_init(|| tokio::sync::broadcast::channel(512).0)
}

pub fn push_system_log(level: &str, message: String) {
    let _ = system_log_bus().send(LogEntryPayload {
        source: "system".to_string(),
        level: level.to_string(),
        message,
        timestamp: chrono::Local::now().to_rfc3339(),
    });
}

pub fn on_setup(app: &tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    crate::install_link::setup(app);
    #[cfg(target_os = "macos")]
    crate::macos_window::setup();

    hide_window_for_autostart(app);

    if let Some(main_window) = app.get_webview_window("main") {
        configure_main_window(&main_window);
    }

    log_follower::manage_shell_tasks(app)?;
    spawn_system_log_forwarder(app.handle().clone());
    tray::build_tray(app)?;

    Ok(())
}

pub fn configure_main_window(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "linux")]
    let _ = window.with_webview(|webview| {
        if let Some(settings) = webview.inner().settings() {
            settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
        }
    });

    #[cfg(not(target_os = "macos"))]
    let _ = window.set_decorations(false);

    let _ = window.set_min_size(Some(tauri::LogicalSize::new(
        crate::MIN_WINDOW_WIDTH as f64,
        crate::MIN_WINDOW_HEIGHT as f64,
    )));
}

fn hide_window_for_autostart(app: &tauri::App) {
    let launched_from_autostart = std::env::args_os().any(|arg| arg == "--autostart");
    if !launched_from_autostart {
        return;
    }

    let minimize = app
        .try_state::<AppState>()
        .is_some_and(|state| state.autostart_minimize_to_tray());
    if !minimize {
        return;
    }

    if let Some(main_window) = app.get_webview_window("main") {
        #[cfg(target_os = "macos")]
        crate::macos_window::hide(&main_window.as_ref().window());

        #[cfg(not(target_os = "macos"))]
        let _ = main_window.hide();
    }
}

fn spawn_system_log_forwarder(app_handle: tauri::AppHandle) {
    let mut rx = system_log_bus().subscribe();
    tauri::async_runtime::spawn(async move {
        use tauri::Emitter as _;
        while let Ok(entry) = rx.recv().await {
            let _ = app_handle.emit_to("main", LOG_ENTRY_EVENT, entry);
        }
    });
}
