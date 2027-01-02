//! CLI error rendering and actionable recovery hints.

use astr_cli_lib::error::{AppError, ErrorKind};

use super::context::OutputFormat;
use super::json_stream;

pub fn render_error(format: OutputFormat, err: &AppError) {
    match format {
        OutputFormat::JsonStream => json_stream::emit_error(err),
        OutputFormat::Json => {
            let envelope = serde_json::json!({
                "ok": false,
                "error": err,
            });
            if let Ok(text) = serde_json::to_string_pretty(&envelope) {
                println!("{text}");
            }
        }
        OutputFormat::Human => {
            eprintln!("error: {err}");
            if let Some(hint) = recovery_hint(err) {
                eprintln!("hint: {hint}");
            }
        }
    }
}

fn recovery_hint(err: &AppError) -> Option<&'static str> {
    match err.kind() {
        ErrorKind::InstanceNotFound => Some("run `astr instance list` or `astr instance create`"),
        ErrorKind::InstanceRunning => Some(
            "use `astr instance stop` for a managed instance. If the daemon crashed, check for a surviving Core process before retrying",
        ),
        ErrorKind::InstanceBusy => Some(
            "wait for the current operation to finish, or stop the foreground run with Ctrl+C in its own terminal",
        ),
        ErrorKind::VersionNotFound => Some("run `astr version list` to see available releases"),
        ErrorKind::PythonNotInstalled => Some("run `astr component install python`"),
        ErrorKind::DaemonUnavailable => Some("run `astr daemon status` or check logs/daemon.log"),
        ErrorKind::ProtocolMismatch => Some(
            "check that the CLI and Launcher use compatible daemon protocols before restarting",
        ),
        _ => None,
    }
}
