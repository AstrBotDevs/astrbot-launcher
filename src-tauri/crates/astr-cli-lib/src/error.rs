//! Application error types and stable CLI exit codes.

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;

/// Application error that can be serialized for `--json` output and IPC.
#[derive(Debug, Clone)]
pub struct AppError {
    kind: ErrorKind,
    message: String,
    payload: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Instance not found
    InstanceNotFound,
    /// Instance is already running or starting
    InstanceRunning,
    /// Instance is not running
    InstanceNotRunning,
    /// Another operation holds the instance lock
    InstanceBusy,
    /// Version not found or not installed
    VersionNotFound,
    /// Configuration error
    Config,
    /// File system error
    Io,
    /// Network error
    Network,
    /// Python runtime / dependency error
    Python,
    /// Python runtime is not installed
    PythonNotInstalled,
    /// Process management error
    Process,
    /// Target files are locked by other processes
    ProcessLocking,
    /// Port is occupied
    PortOccupied,
    /// Host address is invalid or not available
    InvalidHost,
    /// Instance startup timed out
    StartupTimeout,
    /// Backup error
    Backup,
    /// Daemon is not running or could not be reached
    DaemonUnavailable,
    /// CLI and running daemon speak incompatible protocol versions
    ProtocolMismatch,
    /// General error
    Other,
}

impl ErrorKind {
    /// Stable process exit code used by the CLI.
    ///
    /// `0` is success and `2` is reserved by clap for CLI usage errors.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Other => 1,
            Self::InstanceNotFound => 3,
            Self::InstanceRunning => 4,
            Self::InstanceNotRunning => 5,
            Self::InstanceBusy => 6,
            Self::VersionNotFound => 7,
            Self::Config => 8,
            Self::Io => 9,
            Self::Network => 10,
            Self::Python | Self::PythonNotInstalled => 11,
            Self::Process => 12,
            Self::ProcessLocking => 13,
            Self::PortOccupied | Self::InvalidHost => 14,
            Self::StartupTimeout => 15,
            Self::Backup => 16,
            Self::DaemonUnavailable => 18,
            Self::ProtocolMismatch => 19,
        }
    }

    pub fn code(self) -> u32 {
        self.exit_code() as u32
    }
}

impl AppError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            payload: BTreeMap::new(),
        }
    }

    pub fn with_payload(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.payload.insert(key.into(), value.into());
        self
    }

    pub fn instance_not_found(id: &str) -> Self {
        Self::new(
            ErrorKind::InstanceNotFound,
            format!(
                "Instance '{id}' not found. Run 'astr instance list' to see available instances."
            ),
        )
        .with_payload("id", id)
    }

    pub fn instance_running(id: &str) -> Self {
        Self::new(
            ErrorKind::InstanceRunning,
            format!("Instance '{id}' is already running or starting."),
        )
        .with_payload("id", id)
    }

    pub fn instance_not_running(id: &str) -> Self {
        Self::new(
            ErrorKind::InstanceNotRunning,
            format!("Instance '{id}' is not running."),
        )
        .with_payload("id", id)
    }

    pub fn instance_busy(id: &str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::InstanceBusy, detail).with_payload("id", id)
    }

    pub fn version_not_found(version: &str) -> Self {
        Self::new(
            ErrorKind::VersionNotFound,
            format!(
                "Version '{version}' is not installed. Run 'astr version install {version}' first."
            ),
        )
        .with_payload("version", version)
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Config, message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Io, message)
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Network, message)
    }

    pub fn network_with_url(url: &str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Network, detail.into()).with_payload("url", url)
    }

    pub fn python(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Python, message)
    }

    pub fn python_not_installed(component_id: &str, component_name: &str) -> Self {
        Self::new(
            ErrorKind::PythonNotInstalled,
            format!(
                "{component_name} is not installed. Run 'astr component install {component_id}' or 'astr instance start'."
            ),
        )
        .with_payload("component_id", component_id)
        .with_payload("component_name", component_name)
    }

    pub fn process(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Process, message)
    }

    pub fn process_locking(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ProcessLocking, message)
    }

    pub fn port_occupied(port: u16) -> Self {
        Self::new(
            ErrorKind::PortOccupied,
            format!("Port {port} is already in use. Choose another port with --port."),
        )
        .with_payload("port", port.to_string())
    }

    pub fn invalid_host(host: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidHost, host)
    }

    pub fn startup_timeout() -> Self {
        Self::new(
            ErrorKind::StartupTimeout,
            "Instance startup timed out before reporting readiness.",
        )
    }

    pub fn backup(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Backup, message)
    }

    pub fn daemon_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::DaemonUnavailable, message)
    }

    pub fn protocol_mismatch(daemon_version: u32, cli_version: u32) -> Self {
        Self::new(
            ErrorKind::ProtocolMismatch,
            format!(
                "Daemon protocol version ({daemon_version}) does not match CLI ({cli_version}). Run 'astr daemon stop' and retry."
            ),
        )
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Other, message)
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn exit_code(&self) -> i32 {
        self.kind.exit_code()
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn payload(&self) -> &BTreeMap<String, String> {
        &self.payload
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            write!(f, "{:?}", self.kind)
        } else {
            write!(f, "{}", self.message)
        }
    }
}

impl std::error::Error for AppError {}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct as _;
        let mut s = serializer.serialize_struct("AppError", 4)?;
        s.serialize_field("code", &self.kind.code())?;
        s.serialize_field("kind", &self.kind)?;
        s.serialize_field("message", &self.message)?;
        s.serialize_field("payload", &self.payload)?;
        s.end()
    }
}

impl<'de> serde::Deserialize<'de> for AppError {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Repr {
            kind: ErrorKind,
            message: String,
            #[serde(default)]
            payload: BTreeMap<String, String>,
        }
        let repr = Repr::deserialize(deserializer)?;
        Ok(Self {
            kind: repr.kind,
            message: repr.message,
            payload: repr.payload,
        })
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::io(err.to_string())
    }
}

impl From<toml::de::Error> for AppError {
    fn from(err: toml::de::Error) -> Self {
        Self::config(err.to_string())
    }
}

impl From<toml::ser::Error> for AppError {
    fn from(err: toml::ser::Error) -> Self {
        Self::config(err.to_string())
    }
}

impl From<reqwest::Error> for AppError {
    fn from(err: reqwest::Error) -> Self {
        Self::network(err.to_string())
    }
}

impl From<zip::result::ZipError> for AppError {
    fn from(err: zip::result::ZipError) -> Self {
        Self::io(err.to_string())
    }
}

impl From<walkdir::Error> for AppError {
    fn from(err: walkdir::Error) -> Self {
        Self::io(err.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::config(err.to_string())
    }
}

/// Convenient Result type alias.
pub type Result<T> = std::result::Result<T, AppError>;
