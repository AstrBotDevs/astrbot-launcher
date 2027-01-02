//! macOS login auto-start via a per-user LaunchAgent plist.

use std::fs;
use std::path::PathBuf;

use super::{DAEMON_AUTOSTART_ID, DaemonAutostart, render_macos_plist};
use crate::error::{AppError, Result};
use crate::paths::write_atomic;

fn plist_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| AppError::config("Cannot resolve home directory"))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{DAEMON_AUTOSTART_ID}.plist")))
}

pub(super) fn enable(autostart: &DaemonAutostart) -> Result<()> {
    let path = plist_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AppError::io(format!("Failed to create LaunchAgents dir: {e}")))?;
    }
    let plist = render_macos_plist(
        DAEMON_AUTOSTART_ID,
        autostart.launcher.exe(),
        &autostart.daemon_args(),
        &autostart.log_file,
    );
    write_atomic(&path, plist.as_bytes())
}

pub(super) fn disable(_autostart: &DaemonAutostart) -> Result<()> {
    let path = plist_path()?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::io(format!("Failed to remove LaunchAgent: {e}"))),
    }
}

pub(super) fn is_enabled(_autostart: &DaemonAutostart) -> Result<bool> {
    Ok(plist_path()?.exists())
}
