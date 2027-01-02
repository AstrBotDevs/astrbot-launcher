use std::time::Duration;

use tauri::Manager as _;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;

#[allow(clippy::expect_used)]
pub fn build_tray(app: &tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let show = MenuItem::with_id(app, "show", "显示窗口", true, None::<&str>)?;
    let stop_all = MenuItem::with_id(app, "stop_all", "停止所有实例", true, None::<&str>)?;
    let stop_all_and_quit = MenuItem::with_id(
        app,
        "stop_all_and_quit",
        "停止所有实例并退出",
        true,
        None::<&str>,
    )?;
    let restart_daemon =
        MenuItem::with_id(app, "restart_daemon", "重启 Daemon", true, None::<&str>)?;
    let stop_daemon = MenuItem::with_id(app, "stop_daemon", "停止 Daemon", true, None::<&str>)?;
    let quit = MenuItem::with_id(
        app,
        "quit",
        "退出启动器（保留后台实例运行）",
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(
        app,
        &[
            &show,
            &stop_all,
            &stop_all_and_quit,
            &restart_daemon,
            &stop_daemon,
            &quit,
        ],
    )?;

    TrayIconBuilder::new()
        .icon(app.default_window_icon().expect("no default icon").clone())
        .tooltip("AstrBot Launcher")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => crate::show_or_recreate_main_window(app),
            "stop_all" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    stop_all_managed_instances(&handle).await;
                });
            }
            "stop_all_and_quit" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    stop_all_managed_instances(&handle).await;
                    handle.exit(0);
                });
            }
            "restart_daemon" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    restart_background_daemon(&handle).await;
                });
            }
            "stop_daemon" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    stop_background_daemon(&handle).await;
                });
            }
            "quit" => {
                // Managed instances are owned by the detached `astr` daemon
                // and intentionally keep running when the GUI exits.
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let tauri::tray::TrayIconEvent::Click {
                button: tauri::tray::MouseButton::Left,
                ..
            } = event
            {
                crate::show_or_recreate_main_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(())
}

/// Foreground runs are not managed by the daemon.
async fn stop_all_managed_instances(handle: &tauri::AppHandle) {
    let state = handle.state::<crate::commands::AppState>();
    let ctx = state.ctx.read().await;
    let ids = match astr_cli_lib::ops::active_instance_ids(&ctx.paths).await {
        Ok(ids) => ids,
        Err(err) => {
            log::warn!("Tray stop-all status query failed: {err}");
            return;
        }
    };
    for id in ids {
        if let Err(err) = astr_cli_lib::ops::stop_instance(&ctx, &id, false, true).await {
            log::warn!("Tray stop-all failed for {}: {err}", id);
        }
    }
    drop(ctx);
}

/// Restart the detached daemon; its restore pass brings desired instances
/// back according to `persist_instance_state`.
async fn restart_background_daemon(handle: &tauri::AppHandle) {
    if stop_background_daemon(handle).await {
        let state = handle.state::<crate::commands::AppState>();
        let ctx = state.ctx.read().await.clone();
        if let Err(err) = astr_cli_lib::ops::ensure_daemon_started(&ctx).await {
            log::warn!("Tray daemon restart: daemon failed to come back: {err}");
        }
    }
}

/// Ask the daemon to shut down (it stops its managed instances but preserves
/// desired state) and wait for its lifetime lock to release. Foreground
/// `astr run` sessions are not daemon-owned and keep running.
async fn stop_background_daemon(handle: &tauri::AppHandle) -> bool {
    let state = handle.state::<crate::commands::AppState>();
    let paths = state.ctx.read().await.paths.clone();
    match astr_cli_lib::daemon::stop_daemon(&paths, Duration::from_secs(15)).await {
        Ok(running) => running,
        Err(err) => {
            log::warn!("Tray daemon stop failed: {err}");
            false
        }
    }
}
