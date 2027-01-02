//! Tauri event bridge implementing `astr_cli_lib`'s `EventSink` seam.
//!
//! Only real-time payloads cross this bridge (live logs, default credentials,
//! download progress). Domain-state synchronization is the frontend's
//! job: it polls the authoritative queries and invalidates them after the
//! operations it ran itself — no snapshot-diff invalidation events.

use astr_cli_lib::ipc::LogLine;
use astr_cli_lib::progress::{EventSink, ProgressEvent};
use serde::Serialize;
use tauri::{AppHandle, Emitter as _};

pub const LOG_ENTRY_EVENT: &str = "log-entry";
pub const DEFAULT_CREDENTIALS_EVENT: &str = "default-credentials-detected";

#[derive(Debug, Clone, Serialize)]
pub struct LogEntryPayload {
    pub source: String,
    pub level: String,
    pub message: String,
    pub timestamp: String,
}

impl LogEntryPayload {
    pub fn from_instance(source: &str, line: LogLine) -> Self {
        Self {
            source: source.to_owned(),
            level: infer_log_level(&line).to_owned(),
            message: line.message,
            timestamp: line.timestamp,
        }
    }
}

fn infer_log_level(line: &LogLine) -> &'static str {
    let upper = line.message.to_ascii_uppercase();
    if upper.contains("ERROR") || upper.contains("CRITICAL") || upper.contains("TRACEBACK") {
        "error"
    } else if upper.contains("WARNING") || upper.contains("WARN") {
        "warn"
    } else if upper.contains("DEBUG") {
        "debug"
    } else if line.stream == "stderr" {
        "error"
    } else {
        "info"
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DefaultCredentialsPayload {
    pub source: String,
    pub display_name: String,
    pub username: String,
    pub password: String,
}

pub struct AppHandleEventSink {
    app_handle: AppHandle,
}

impl AppHandleEventSink {
    pub fn new(app_handle: &AppHandle) -> Self {
        Self {
            app_handle: app_handle.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct DownloadProgressPayload<'a> {
    id: &'a str,
    progress: Option<u8>,
    step: &'a str,
}

impl EventSink for AppHandleEventSink {
    fn emit(&self, event: ProgressEvent) {
        if event.kind == "download" {
            let payload = DownloadProgressPayload {
                id: &event.id,
                progress: event.progress,
                step: &event.step,
            };
            let _ = self.app_handle.emit("download-progress", payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_and_live_lines_share_the_same_frontend_payload() {
        for (stream, message, level) in [
            ("stdout", "normal", "info"),
            ("stderr", "failure", "error"),
            ("stderr", "WARNING: retry", "warn"),
            ("stdout", "Traceback (most recent call last)", "error"),
            ("stdout", "[debug] detail", "debug"),
        ] {
            let raw = format!("2026-01-01T00:00:00Z [{stream}] {message}");
            let disk = astr_cli_lib::supervisor::logs::parse_persisted_line(&raw);
            let live = LogLine {
                replay: false,
                ..disk.clone()
            };
            for line in [disk, live] {
                let entry = LogEntryPayload::from_instance("demo", line);
                assert_eq!(entry.source, "demo");
                assert_eq!(entry.timestamp, "2026-01-01T00:00:00Z");
                assert_eq!(entry.level, level);
                assert_eq!(entry.message, message);
            }
        }
    }
}
