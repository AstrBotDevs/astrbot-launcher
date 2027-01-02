//! Output helpers keeping `--json` stdout strictly machine-readable.

use serde::Serialize;

use astr_cli_lib::error::Result;
use astr_cli_lib::instance::types::InstanceState;
use astr_cli_lib::ipc::protocol::LogLine;
use astr_cli_lib::progress::{EventSink, ProgressEvent};

use super::context::{CliContext, OutputFormat};
use super::json_stream;
use super::progress::CliProgressSink;

/// Whether stdout uses a machine-readable JSON format (`--json` or `--json-stream`).
pub fn is_json(ctx: &CliContext) -> bool {
    matches!(ctx.format, OutputFormat::Json | OutputFormat::JsonStream)
}

pub fn print_json<T: Serialize + ?Sized>(value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    println!("{text}");
    Ok(())
}

/// Emit the final result of a command: pretty JSON on stdout when `--json`,
/// a terminal `result` NDJSON frame when `--json-stream`, otherwise invoke the
/// human renderer (which must also write to stdout).
pub fn emit_result<T, F>(ctx: &CliContext, value: &T, human: F) -> Result<()>
where
    T: Serialize + ?Sized,
    F: FnOnce(&T),
{
    match ctx.format {
        OutputFormat::Json => print_json(value),
        OutputFormat::JsonStream => {
            json_stream::emit_result(value);
            Ok(())
        }
        OutputFormat::Human => {
            human(value);
            Ok(())
        }
    }
}

pub fn emit_ok(ctx: &CliContext, action: &str, data: serde_json::Value) -> Result<()> {
    match ctx.format {
        OutputFormat::Json | OutputFormat::JsonStream => {
            let mut envelope = serde_json::json!({
                "ok": true,
                "action": action,
            });
            if let Some(obj) = envelope.as_object_mut() {
                obj.insert("data".to_string(), data);
            }
            if ctx.format == OutputFormat::JsonStream {
                json_stream::emit_result(&envelope);
                Ok(())
            } else {
                print_json(&envelope)
            }
        }
        OutputFormat::Human => {
            if !ctx.quiet {
                println!("{action}: ok");
            }
            Ok(())
        }
    }
}

/// Emit a non-fatal cleanup warning without polluting `--json-stream` stderr.
pub fn emit_warning(ctx: &CliContext, message: &str) {
    if ctx.format == OutputFormat::JsonStream {
        json_stream::emit_diagnostic("warn", "astr", message);
    } else {
        eprintln!("warning: {message}");
    }
}

/// Forward daemon progress events during `start`/`restart` to stderr (or as
/// NDJSON frames in `--json-stream` mode). Never corrupts `--json` stdout.
pub struct RuntimeEventForwarder {
    format: OutputFormat,
    quiet: bool,
    sink: CliProgressSink,
}

impl RuntimeEventForwarder {
    pub fn new(ctx: &CliContext) -> Self {
        Self {
            format: ctx.format,
            quiet: ctx.quiet,
            sink: CliProgressSink::new(),
        }
    }

    pub fn forward(&mut self, ev: ProgressEvent) {
        if self.quiet {
            return;
        }
        match self.format {
            OutputFormat::JsonStream => json_stream::emit_progress(&ev),
            OutputFormat::Json => {}
            OutputFormat::Human => {
                if ev.step == "log" {
                    self.sink.clear_active_line();
                    eprintln!("  {}", ev.message);
                } else {
                    self.sink.emit(ev);
                }
            }
        }
    }
}

pub fn print_log_line(ctx: &CliContext, line: &LogLine) {
    match ctx.format {
        OutputFormat::Json => {
            let _ = serde_json::to_string(line).map(|s| println!("{s}"));
        }
        OutputFormat::JsonStream => json_stream::emit_log(line),
        OutputFormat::Human => println!("{}", line.format_human()),
    }
}

pub fn format_state(state: InstanceState) -> &'static str {
    match state {
        InstanceState::Stopped => "stopped",
        InstanceState::Starting => "starting",
        InstanceState::Running => "running",
        InstanceState::Stopping => "stopping",
        InstanceState::Unknown => "unknown",
    }
}
