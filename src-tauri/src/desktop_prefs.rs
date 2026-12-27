//! Desktop-only preferences stored in `<data_dir>/desktop.json`.
//!
//! These settings belong to the GUI shell (tray, window theme, GUI login
//! autostart, and whether the daemon restores instances) rather than the
//! shared CLI/daemon `config.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

const DESKTOP_PREFS_FILE: &str = "desktop.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPrefs {
    pub theme_preference: ThemePreference,
    pub close_to_tray: bool,
    pub autostart_minimize_to_tray: bool,
    pub persist_instance_state: bool,
}

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            theme_preference: ThemePreference::System,
            close_to_tray: true,
            autostart_minimize_to_tray: false,
            persist_instance_state: true,
        }
    }
}

fn prefs_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DESKTOP_PREFS_FILE)
}

pub fn load_desktop_prefs(data_dir: &Path) -> DesktopPrefs {
    let path = prefs_path(data_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return DesktopPrefs::default();
    };
    match serde_json::from_str::<DesktopPrefs>(&raw) {
        Ok(prefs) => prefs,
        Err(err) => {
            log::warn!("Failed to parse {}: {err}; using defaults", path.display());
            DesktopPrefs::default()
        }
    }
}

pub fn save_desktop_prefs(data_dir: &Path, prefs: &DesktopPrefs) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(prefs)
        .map_err(|e| AppError::config(format!("Failed to serialize desktop preferences: {e}")))?;
    astr_cli_lib::paths::write_atomic(&prefs_path(data_dir), &bytes)?;
    Ok(())
}
