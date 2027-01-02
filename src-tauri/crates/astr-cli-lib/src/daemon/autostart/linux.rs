//! Linux login auto-start via an XDG autostart `.desktop` entry.

use std::fs;
use std::path::PathBuf;

use super::{DaemonAutostart, render_linux_desktop};
use crate::error::{AppError, Result};
use crate::paths::write_atomic;

fn desktop_path() -> Result<PathBuf> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .ok_or_else(|| AppError::config("Cannot resolve XDG config directory"))?;
    Ok(config_home
        .join("autostart")
        .join("astrbot-launcher-daemon.desktop"))
}

pub(super) fn enable(autostart: &DaemonAutostart) -> Result<()> {
    let path = desktop_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AppError::io(format!("Failed to create autostart dir: {e}")))?;
    }
    let entry = render_linux_desktop(autostart.launcher.exe(), &autostart.daemon_args());
    write_atomic(&path, entry.as_bytes())
}

pub(super) fn disable(_autostart: &DaemonAutostart) -> Result<()> {
    let path = desktop_path()?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::io(format!(
            "Failed to remove autostart entry: {e}"
        ))),
    }
}

pub(super) fn is_enabled(_autostart: &DaemonAutostart) -> Result<bool> {
    Ok(desktop_path()?.exists())
}
