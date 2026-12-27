//! Offline library-only test environment: an in-process daemon harness over
//! the shared fixtures (staged host Python/uv, mock Core archives, mock
//! release server) from `astr-test-support`.

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use astr_cli_lib::context::AppContext;
use astr_cli_lib::daemon::launcher::DaemonLauncher;
use astr_cli_lib::daemon::{self};
use astr_cli_lib::ipc::DaemonClient;
use astr_cli_lib::paths::Paths;
use astr_cli_lib::progress::{EventSink, ProgressEvent};
use tempfile::TempDir;

pub use astr_test_support::{
    MockReleaseServer, TEST_VERSION, http_get_status, sha256_hex, stage_host_python, stage_host_uv,
    write_config, write_mock_version,
};

/// Point the built-in `default` instance at the staged mock version. The
/// built-in row always exists (with a lazy empty version); tests that
/// exercise daemon flows seed it directly because manually creating the
/// reserved id is rejected.
pub fn seed_builtin_version(paths: &astr_cli_lib::paths::Paths) {
    astr_cli_lib::config::AppManifest::update(paths, |m| {
        m.instances
            .get_mut("default")
            .expect("built-in row")
            .version = TEST_VERSION.to_string();
        Ok(())
    })
    .expect("seed built-in version");
}

/// Records every [`ProgressEvent`] emitted by the library.
#[derive(Default)]
pub struct RecordingSink {
    pub events: Mutex<Vec<ProgressEvent>>,
}

impl EventSink for RecordingSink {
    fn emit(&self, event: ProgressEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}

impl RecordingSink {
    pub fn snapshot(&self) -> Vec<ProgressEvent> {
        self.events
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

pub struct TestEnv {
    _temp: TempDir,
    pub data_dir: std::path::PathBuf,
    pub sink: Arc<RecordingSink>,
    launcher: DaemonLauncher,
}

impl TestEnv {
    pub fn new() -> Self {
        Self::build(true, false, None)
    }

    /// Staged Python + uv, mock GitHub proxy configured, but no local version zip.
    pub fn empty_with_proxy(github_proxy: &str) -> Self {
        let temp = tempfile::tempdir().expect("create temp dir");
        let data_dir = temp.path().join("astr-data");
        fs::create_dir_all(&data_dir).expect("create data dir");
        stage_host_python(&data_dir);
        stage_host_uv(&data_dir);
        write_config(&data_dir, Some(github_proxy));
        let launcher = DaemonLauncher::new(temp.path().join("in-process-daemon"))
            .expect("valid launcher path");
        Self {
            _temp: temp,
            data_dir,
            sink: Arc::new(RecordingSink::default()),
            launcher,
        }
    }

    pub fn build(
        stage_components: bool,
        with_requirements: bool,
        github_proxy: Option<&str>,
    ) -> Self {
        let temp = tempfile::tempdir().expect("create temp dir");
        let data_dir = temp.path().join("astr-data");
        fs::create_dir_all(&data_dir).expect("create data dir");

        if stage_components {
            stage_host_python(&data_dir);
            stage_host_uv(&data_dir);
        }
        write_config(&data_dir, github_proxy);
        write_mock_version(&data_dir, TEST_VERSION, with_requirements);

        let launcher = DaemonLauncher::new(temp.path().join("in-process-daemon"))
            .expect("valid launcher path");
        let env = Self {
            _temp: temp,
            data_dir,
            sink: Arc::new(RecordingSink::default()),
            launcher,
        };
        astr_cli_lib::instance::rebuild::rebuild_instance_manifest_from_disk(&env.paths())
            .expect("rebuild manifest from staged mock version");
        env
    }

    pub fn paths(&self) -> Paths {
        Paths::new(self.data_dir.clone()).expect("valid paths")
    }

    pub fn ctx(&self) -> AppContext {
        AppContext::with_launcher_and_data_dir(
            Some(&self.data_dir),
            self.sink.clone(),
            self.launcher.clone(),
        )
        .expect("build AppContext")
    }

    pub fn pid_alive(pid: u32) -> bool {
        astr_cli_lib::proc::is_process_alive(pid)
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        // Best-effort cleanup if a test panicked before stopping instances.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let paths = self.paths();
            let launcher = self.launcher.clone();
            let sink = self.sink.clone();
            let data_dir = self.data_dir.clone();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                tokio::task::block_in_place(|| {
                    handle.block_on(async {
                        if let Ok(ctx) =
                            AppContext::with_launcher_and_data_dir(Some(&data_dir), sink, launcher)
                            && let Ok(states) = astr_cli_lib::ops::collect_status(&ctx, None).await
                        {
                            for row in states {
                                let _ = astr_cli_lib::ops::stop_instance(&ctx, &row.id, true, true)
                                    .await;
                            }
                        }
                        let _ = daemon::stop_daemon(&paths, Duration::from_secs(10)).await;
                    });
                });
            }));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Runs the real daemon loop (`daemon::serve`) in-process on the test runtime.
/// Library operations still go through real local-socket IPC + bearer auth,
/// without spawning the `astr` CLI binary.
pub struct DaemonGuard {
    paths: Paths,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl DaemonGuard {
    pub async fn start(env: &TestEnv) -> Self {
        Self::start_with_options(env, daemon::DaemonServeOptions::for_paths(&env.paths())).await
    }

    pub async fn start_with_options(env: &TestEnv, options: daemon::DaemonServeOptions) -> Self {
        let paths = env.paths();
        let ctx = env.ctx();
        let handle = tokio::spawn(async move {
            if let Err(e) = daemon::serve_with(ctx, options).await {
                eprintln!("in-process daemon exited: {e}");
            }
        });
        Self::wait_ready(paths, handle).await
    }

    async fn wait_ready(paths: Paths, handle: tokio::task::JoinHandle<()>) -> Self {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = DaemonClient::connect_existing(&paths).await {
                return Self {
                    paths,
                    handle: Some(handle),
                };
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        handle.abort();
        panic!("in-process daemon did not become ready within 5s");
    }

    pub async fn stop(mut self) {
        let _ = daemon::stop_daemon(&self.paths, Duration::from_secs(10)).await;
        if let Some(handle) = self.handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(10), handle).await;
        }
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}
