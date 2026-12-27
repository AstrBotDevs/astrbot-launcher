//! Local IPC transport (Windows Named Pipes / Unix Domain Sockets via `interprocess`).

use std::fs::{self, OpenOptions};
use std::io;
use std::path::PathBuf;

use interprocess::local_socket::{
    GenericNamespaced, ToNsName as _, tokio::Stream, traits::tokio::Stream as _,
};
use serde::Serialize;
use tokio::io::{AsyncBufRead, AsyncReadExt as _, AsyncWriteExt};

use crate::error::{AppError, Result};
use crate::paths::{Paths, write_atomic};

use super::protocol::{ClientEnvelope, ServerEnvelope};

/// Maximum size of a single JSON line on the IPC wire (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Per-user, per-data-dir socket name (44 ASCII chars, fits Linux abstract namespace).
pub fn socket_name(paths: &Paths) -> String {
    let canonical = fs::canonicalize(paths.root())
        .unwrap_or_else(|_| paths.root().to_path_buf())
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();

    let user = current_user_tag();
    let digest = blake3::hash(format!("{user}:{canonical}").as_bytes()).to_hex();
    let short = digest.get(..32).unwrap_or(&digest);
    format!("astr-daemon-{short}")
}

fn current_user_tag() -> String {
    #[cfg(unix)]
    {
        // SAFETY: geteuid is always safe and has no side effects.
        unsafe { libc::geteuid() }.to_string()
    }
    #[cfg(windows)]
    {
        std::env::var("USERNAME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| "default".to_string())
    }
    #[cfg(not(any(unix, windows)))]
    {
        "default".to_string()
    }
}

pub fn token_file_path(paths: &Paths) -> PathBuf {
    paths.run_dir().join("daemon.token")
}

/// Load the per-data-dir IPC bearer token WITHOUT creating it.
///
/// Health probes are read-only: they must not write a fresh token into the
/// data directory just by observing daemon state.
pub fn load_token(paths: &Paths) -> Option<String> {
    let raw = fs::read_to_string(token_file_path(paths)).ok()?;
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Load or generate the per-data-dir IPC bearer token.
pub fn load_or_create_token(paths: &Paths) -> Result<String> {
    if let Some(token) = load_token(paths) {
        return Ok(token);
    }

    // Two UUIDv4 values in simple hex form = 64 lowercase hex chars (256 bits).
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    write_atomic(&token_file_path(paths), token.as_bytes())?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(e) =
            fs::set_permissions(token_file_path(paths), fs::Permissions::from_mode(0o600))
        {
            log::warn!("Failed to restrict daemon token permissions: {e}");
        }
    }

    Ok(token)
}

pub fn to_name(name: &str) -> Result<interprocess::local_socket::Name<'_>> {
    name.to_ns_name::<GenericNamespaced>()
        .map_err(|e| AppError::daemon_unavailable(format!("Invalid socket name: {e}")))
}

pub async fn connect(paths: &Paths) -> Result<Stream> {
    let name_str = socket_name(paths);
    let name = to_name(&name_str)?;
    Stream::connect(name)
        .await
        .map_err(|e| AppError::daemon_unavailable(format!("Cannot connect to daemon socket: {e}")))
}

pub async fn write_json_line<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: AsyncWriteExt + Unpin,
    T: Serialize,
{
    let mut bytes = serde_json::to_vec(value)
        .map_err(|e| AppError::other(format!("Failed to encode IPC message: {e}")))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(AppError::other("IPC message exceeds maximum frame size"));
    }
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| AppError::daemon_unavailable(format!("Failed to write to daemon: {e}")))
}

pub async fn read_json_line<R, T>(reader: &mut R) -> Result<Option<T>>
where
    R: AsyncBufRead + Unpin,
    T: serde::de::DeserializeOwned,
{
    let mut buf = Vec::with_capacity(4096);
    loop {
        let mut byte = [0u8; 1];
        match reader.read(&mut byte).await {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                break;
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                buf.push(byte[0]);
                if buf.len() > MAX_FRAME_BYTES {
                    return Err(AppError::daemon_unavailable(
                        "IPC frame exceeded 16 MiB limit",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(AppError::daemon_unavailable(format!(
                    "Failed to read from daemon: {e}"
                )));
            }
        }
    }

    serde_json::from_slice::<T>(&buf)
        .map(Some)
        .map_err(|e| AppError::daemon_unavailable(format!("Malformed IPC frame: {e}")))
}

pub async fn write_client_envelope<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    env: &ClientEnvelope,
) -> Result<()> {
    write_json_line(writer, env).await
}

pub async fn write_server_envelope<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    env: &ServerEnvelope,
) -> Result<()> {
    write_json_line(writer, env).await
}

/// Open the daemon log file for appending.
pub fn open_daemon_log(paths: &Paths) -> Result<fs::File> {
    let path = paths.daemon_log_file();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| AppError::io(e.to_string()))?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| AppError::io(format!("Failed to open daemon log {}: {e}", path.display())))
}
