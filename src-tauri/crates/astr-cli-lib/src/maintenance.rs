//! Startup and post-change maintenance tasks.
//!
//! These reconcile persisted state with on-disk reality, keeping read paths
//! free of surprise side effects.

use crate::config::{AppConfig, AppManifest};
use crate::paths::Paths;

/// Materialize missing config/manifest files with defaults.
pub fn reconcile_config(paths: &Paths, config: &mut AppConfig) {
    if paths.root().exists() {
        if !paths.manifest_file().exists()
            && let Err(e) = AppManifest::update(paths, |_m| Ok(()))
        {
            log::warn!("Failed to initialize manifest: {e}");
        }
        if !paths.config_file().exists()
            && let Err(e) = config.save_locked(paths)
        {
            log::warn!("Failed to initialize config: {e}");
        }
    }
}
