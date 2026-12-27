//! Resolves the `astr` executable used to spawn background daemons and helpers.

use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};

/// Identifies the `astr` binary that hosts `daemon serve` and `__ctrlc`.
///
/// CLI processes default to `current_exe()`, while embedded frontends (e.g.
/// the Tauri launcher) must point this at the bundled `astr` sidecar rather
/// than the GUI executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonLauncher {
    exe: PathBuf,
}

impl DaemonLauncher {
    pub fn new(exe: impl Into<PathBuf>) -> Result<Self> {
        let exe = exe.into();
        if exe.as_os_str().is_empty() || !exe.is_absolute() {
            return Err(AppError::daemon_unavailable(format!(
                "Daemon executable path must be absolute: {}",
                exe.display()
            )));
        }
        Ok(Self { exe })
    }

    pub fn current_exe() -> Result<Self> {
        let exe = std::env::current_exe().map_err(|e| {
            AppError::daemon_unavailable(format!("Cannot locate current executable: {e}"))
        })?;
        Self::new(exe)
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }
}
