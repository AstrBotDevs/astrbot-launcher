//! Reusable application context shared by CLI commands, foreground runs, and
//! embedded frontends (e.g. Desktop).

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use reqwest::Client;

use crate::config::{AppConfig, AppManifest};
use crate::daemon::launcher::DaemonLauncher;
use crate::error::Result;
use crate::network::build_http_client_from_config;
use crate::paths::Paths;
use crate::progress::EventSink;

/// Bundles resolved storage paths, effective configuration, an HTTP client,
/// the `astr` sidecar launcher, and a progress [`EventSink`].
///
/// Presentation concerns (human vs JSON output, quiet mode, interactive
/// confirmation) belong to the frontend and are intentionally not part of the
/// library context.
///
/// Cheap to clone: callers can snapshot a context under a brief lock and run
/// long async work without holding the shared context lock across awaits.
#[derive(Clone)]
pub struct AppContext {
    pub paths: Paths,
    pub config: AppConfig,
    pub client: Client,
    pub launcher: DaemonLauncher,
    sink: Arc<dyn EventSink>,
    config_stamp: Option<(SystemTime, u64)>,
}

impl AppContext {
    pub fn new(data_dir: Option<&Path>, sink: Arc<dyn EventSink>) -> Result<Self> {
        Self::with_launcher_and_data_dir(data_dir, sink, DaemonLauncher::current_exe()?)
    }

    pub fn with_launcher_and_data_dir(
        data_dir: Option<&Path>,
        sink: Arc<dyn EventSink>,
        launcher: DaemonLauncher,
    ) -> Result<Self> {
        let paths = Paths::resolve(data_dir)?;
        let config = AppConfig::load(&paths)?;
        Self::with_launcher(paths, config, sink, launcher)
    }

    pub fn with_paths(paths: Paths, config: AppConfig, sink: Arc<dyn EventSink>) -> Result<Self> {
        Self::with_launcher(paths, config, sink, DaemonLauncher::current_exe()?)
    }

    pub fn with_launcher(
        paths: Paths,
        mut config: AppConfig,
        sink: Arc<dyn EventSink>,
        launcher: DaemonLauncher,
    ) -> Result<Self> {
        crate::maintenance::reconcile_config(&paths, &mut config);
        // The built-in `default` instance always exists. This only writes the
        // manifest record (materializing the data-dir skeleton on a brand-new
        // install) — never network, deployment, or daemon work.
        crate::instance::crud::ensure_builtin_instance(&paths)?;
        let client = build_http_client_from_config(&config)?;
        let config_stamp = config_file_stamp(&paths);
        Ok(Self {
            paths,
            config,
            client,
            launcher,
            sink,
            config_stamp,
        })
    }

    pub fn sink(&self) -> &dyn EventSink {
        self.sink.as_ref()
    }

    pub fn rebuild_client(&mut self) -> Result<()> {
        self.client = build_http_client_from_config(&self.config)?;
        Ok(())
    }

    /// Reload `config.toml` from disk when another process (CLI or GUI) has
    /// modified it since this context was built or last reloaded.
    pub fn reload_config_if_changed(&mut self) -> Result<bool> {
        let stamp = config_file_stamp(&self.paths);
        if stamp == self.config_stamp {
            return Ok(false);
        }
        let mut config = AppConfig::load(&self.paths)?;
        crate::maintenance::reconcile_config(&self.paths, &mut config);
        if config != self.config {
            self.config = config;
            self.rebuild_client()?;
        }
        self.config_stamp = stamp;
        Ok(true)
    }

    pub fn manifest(&self) -> Result<Arc<AppManifest>> {
        Ok(Arc::new(AppManifest::load(&self.paths)?))
    }

    pub fn ensure_initialized(&self) -> Result<()> {
        self.paths.ensure_dirs()?;
        self.paths.probe_writable()
    }
}

fn config_file_stamp(paths: &Paths) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(paths.config_file()).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}
