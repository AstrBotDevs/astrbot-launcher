//! Daemon connection handshake, token authentication, and on-demand spawning.

use std::io;
#[cfg(not(target_os = "windows"))]
use std::process::Stdio;
use std::time::{Duration, Instant};

use interprocess::local_socket::{tokio::Stream, traits::tokio::Stream as _};
use tokio::io::{BufReader, BufWriter};

use crate::daemon::launcher::DaemonLauncher;
use crate::error::{AppError, Result};
use crate::locking::FileLock;
use crate::paths::Paths;

use super::DaemonClient;
use crate::ipc::protocol::{DaemonInfo, PROTOCOL_VERSION, ServerMessage};
use crate::ipc::transport::load_token;
#[cfg(not(target_os = "windows"))]
use crate::ipc::transport::open_daemon_log;
use crate::ipc::transport::{socket_name, to_name};

/// Hard upper bound for a single health probe: connect + handshake + ping.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
const PROBE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

impl DaemonClient {
    /// Authenticate once and retain the connection for subsequent status or control RPCs.
    /// Only an absent listener without a live lock owner is safe to treat as offline.
    pub(crate) async fn checked_session(paths: &Paths) -> Result<Option<(Self, DaemonInfo)>> {
        let session = Self::open_session(paths).await?;
        if session.is_none() && FileLock::is_held(paths, "daemon")? {
            return Err(AppError::daemon_unavailable(
                "The daemon lock is held but the IPC socket is unreachable",
            ));
        }
        Ok(session)
    }

    /// Spawn coordination also uses this while a new daemon is still binding its socket.
    pub async fn connect_existing(paths: &Paths) -> Result<Option<Self>> {
        Ok(Self::open_session(paths).await?.map(|(client, _)| client))
    }

    async fn open_session(paths: &Paths) -> Result<Option<(Self, DaemonInfo)>> {
        tokio::time::timeout(PROBE_TIMEOUT, Self::authenticate(paths))
            .await
            .map_err(|_| AppError::daemon_unavailable("Timed out authenticating daemon"))?
    }

    async fn authenticate(paths: &Paths) -> Result<Option<(Self, DaemonInfo)>> {
        let name_str = socket_name(paths);
        let name = to_name(&name_str)?;
        let stream = match tokio::time::timeout(PROBE_CONNECT_TIMEOUT, Stream::connect(name)).await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Ok(Err(e)) => {
                return Err(AppError::daemon_unavailable(format!(
                    "Failed to connect to daemon: {e}"
                )));
            }
            Err(_) => {
                return Err(AppError::daemon_unavailable(
                    "Timed out connecting to daemon",
                ));
            }
        };
        let token = load_token(paths)
            .ok_or_else(|| AppError::daemon_unavailable("Daemon IPC token is missing"))?;
        let (read_half, write_half) = tokio::io::split(stream);
        let mut client = Self {
            reader: BufReader::new(read_half),
            writer: BufWriter::new(write_half),
            token,
            next_id: 1,
        };

        // Server sends Hello immediately upon connection.
        let hello = match tokio::time::timeout(PROBE_HANDSHAKE_TIMEOUT, client.read_message()).await
        {
            Ok(Ok(msg)) => msg,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(AppError::daemon_unavailable(
                    "Timed out waiting for daemon handshake",
                ));
            }
        };

        match hello {
            ServerMessage::Hello { protocol_version } => {
                if protocol_version != PROTOCOL_VERSION {
                    return Err(AppError::protocol_mismatch(
                        protocol_version,
                        PROTOCOL_VERSION,
                    ));
                }
            }
            ServerMessage::Error(e) => return Err(e),
            other => {
                return Err(AppError::daemon_unavailable(format!(
                    "Unexpected handshake message: {other:?}"
                )));
            }
        }

        // Authenticate with a Ping before trusting the endpoint.
        let info = client.ping().await?;
        Ok(Some((client, info)))
    }

    /// Connect to the daemon, spawning it on demand if necessary.
    ///
    /// Uses a cross-process `daemon-spawn` lock + double-checked connect so
    /// concurrent `astr instance start` calls never spawn duplicate daemons.
    pub async fn ensure_running(paths: &Paths) -> Result<Self> {
        Self::ensure_running_with(paths, &DaemonLauncher::current_exe()?).await
    }

    /// Like [`Self::ensure_running`], but spawns `launcher.exe()` instead of
    /// `current_exe()` when no daemon is running.
    pub async fn ensure_running_with(paths: &Paths, launcher: &DaemonLauncher) -> Result<Self> {
        if let Some(client) = Self::connect_existing(paths).await? {
            return Ok(client);
        }

        // A daemon transition is in flight. `stopping` is a hard refusal —
        // spawning now would race the shutdown. `restarting` means a
        // replacement daemon is on its way: wait for it instead of spawning
        // a duplicate, and only fall through to spawn when that promise was
        // broken (the initiator died; the marker TTL covers the rest).
        match crate::daemon::transition::current(paths) {
            Some(crate::daemon::transition::DaemonTransition::Stopping) => {
                return Err(AppError::daemon_unavailable(
                    "The daemon is stopping; wait for it to finish, then retry",
                ));
            }
            Some(crate::daemon::transition::DaemonTransition::Restarting) => {
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if let Some(client) = Self::connect_existing(paths).await? {
                        return Ok(client);
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
            None => {}
        }

        let paths_owned = paths.clone();
        let _spawn_guard = tokio::task::spawn_blocking(move || {
            FileLock::acquire(&paths_owned, "daemon-spawn", Duration::from_secs(30))
        })
        .await
        .map_err(|e| AppError::other(format!("Spawn lock task failed: {e}")))??;

        // Another CLI may have started the daemon while we waited for the lock.
        if let Some(client) = Self::connect_existing(paths).await? {
            return Ok(client);
        }

        spawn_daemon_process(paths, launcher)?;

        let deadline = Instant::now() + Duration::from_secs(15);
        let mut last_err: Option<AppError> = None;
        while Instant::now() < deadline {
            match Self::connect_existing(paths).await {
                Ok(Some(client)) => return Ok(client),
                Ok(None) => {}
                Err(e) => {
                    if e.kind() == crate::error::ErrorKind::ProtocolMismatch {
                        return Err(e);
                    }
                    last_err = Some(e);
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let mut err = last_err.unwrap_or_else(|| {
            AppError::daemon_unavailable(format!(
                "Daemon did not become ready within 15s. Check log: {}",
                paths.daemon_log_file().display()
            ))
        });
        err = err.with_payload("log_file", paths.daemon_log_file().display().to_string());
        Err(err)
    }
}

fn spawn_daemon_process(paths: &Paths, launcher: &DaemonLauncher) -> Result<()> {
    // The daemon is spawned with the caller's already-resolved data root.
    // Every entry point (CLI, desktop launcher, autostart) resolves through
    // the same shared rule (`paths::resolve_data_root`), so the daemon always
    // lands in the same data universe as its spawner — the explicit
    // `--data-dir` below is that rule's output, not a competing one.
    let exe = launcher.exe();

    let args = [
        std::ffi::OsString::from("daemon"),
        std::ffi::OsString::from("serve"),
        std::ffi::OsString::from("--data-dir"),
        paths.root().as_os_str().to_os_string(),
    ];

    #[cfg(target_os = "windows")]
    {
        // Restrict inherited handles to NUL + daemon.log so callers capturing
        // `astr instance start` stdout/stderr do not wait on pipe EOF for the daemon's
        // entire lifetime.
        crate::proc::spawn_detached_with_log(exe, &args, &paths.daemon_log_file())?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        let log = open_daemon_log(paths)?;
        let log_err = log
            .try_clone()
            .map_err(|e| AppError::io(format!("Failed to clone daemon log handle: {e}")))?;
        let mut cmd = std::process::Command::new(exe);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            // New process group so terminal Ctrl+C does not reach the daemon.
            cmd.process_group(0);
        }

        let child = cmd.spawn().map_err(|e| {
            AppError::daemon_unavailable(format!("Failed to spawn daemon process: {e}"))
        })?;
        // Detach: the daemon must outlive the CLI process.
        std::mem::drop(child);
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::ipc::transport::socket_name;

    #[tokio::test]
    async fn probe_reports_offline_when_nothing_listens() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        let probe = crate::ops::daemon_health(&paths).await;
        assert!(
            probe.health == crate::ipc::DaemonHealth::Offline,
            "empty data dir must probe offline: {probe:?}"
        );
    }

    #[tokio::test]
    async fn probe_reports_unhealthy_when_socket_exists_but_daemon_is_defunct() {
        use interprocess::local_socket::{ListenerOptions, traits::Listener as _};

        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("data");
        std::fs::create_dir_all(&root).expect("mkdir");
        let paths = Paths::new(root).expect("paths");

        // A valid token so the probe reaches the handshake stage, where the
        // fake server closes the connection instead of sending a Hello.
        std::fs::create_dir_all(paths.run_dir()).expect("run dir");
        std::fs::write(
            crate::ipc::transport::token_file_path(&paths),
            "a".repeat(64),
        )
        .expect("write token");

        // A fake "daemon" that accepts one connection then immediately closes
        // it without sending a Hello — the hung/crashed-listener shape.
        // Only one accept: after the probe connects and we drop the stream,
        // the listener has no pending accepts left and the thread exits.
        let name_str = socket_name(&paths);
        let name = to_name(&name_str).expect("name");
        let listener = ListenerOptions::new()
            .name(name)
            .create_sync()
            .expect("bind fake daemon socket");
        let server = tokio::task::spawn_blocking(move || {
            // Accept a single connection, hold it briefly so the client
            // finishes its connect handshake, then close without sending
            // anything — the defunct-daemon shape the probe must detect.
            if let Ok(stream) = listener.accept() {
                std::thread::sleep(std::time::Duration::from_millis(200));
                drop(stream);
            }
        });

        let probe = crate::ops::daemon_health(&paths).await;
        assert_eq!(probe.health, crate::ipc::DaemonHealth::Unhealthy);
        assert!(probe.health_reason.is_some_and(|s| !s.is_empty()));
        server.await.expect("fake daemon");
    }
}
