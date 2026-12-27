//! NDJSON event stream output (`--json-stream`).
//!
//! Every frame is one compact JSON object followed by `\n` and flushed
//! immediately: `{"type":"progress|log|diagnostic|result|error","data":...}`.
//! Writes hold the process-wide stdout lock for the whole line so frames from
//! the progress sink, `log` records, and final results never interleave.
//! Every stream terminates with exactly one `result` or `error` frame.

use std::io::{self, Write as _};

use serde::Serialize;

use astr_cli_lib::error::AppError;
use astr_cli_lib::ipc::protocol::LogLine;
use astr_cli_lib::progress::{EventSink, ProgressEvent};

#[derive(Debug, Serialize)]
struct Frame<'a, T: ?Sized> {
    #[serde(rename = "type")]
    kind: &'static str,
    data: &'a T,
}

#[derive(Debug, Serialize)]
struct Diagnostic<'a> {
    level: &'a str,
    target: &'a str,
    message: &'a str,
}

pub fn write_frame_to<W: io::Write, T: Serialize + ?Sized>(
    out: &mut W,
    kind: &'static str,
    data: &T,
) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &Frame { kind, data })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    out.write_all(b"\n")
}

pub fn write_value_frame<T: Serialize + ?Sized>(kind: &'static str, data: &T) {
    let mut out = io::stdout().lock();
    if write_frame_to(&mut out, kind, data).is_err() {
        // Serialization failure (or broken pipe): never write partial non-JSON
        // text to stdout. A serialization error here is only reachable for
        // non-string map keys or custom Serialize impls, which our frames lack.
        let fallback = AppError::other(format!("Failed to serialize '{kind}' event frame"));
        let _ = write_frame_to(&mut out, "error", &fallback);
    }
    let _ = out.flush();
}

pub fn emit_progress(event: &ProgressEvent) {
    write_value_frame("progress", event);
}

pub fn emit_log(line: &LogLine) {
    write_value_frame("log", line);
}

pub fn emit_diagnostic(level: &str, target: &str, message: &str) {
    write_value_frame(
        "diagnostic",
        &Diagnostic {
            level,
            target,
            message,
        },
    );
}

pub fn emit_result<T: Serialize + ?Sized>(value: &T) {
    write_value_frame("result", value);
}

pub fn emit_error(err: &AppError) {
    write_value_frame("error", err);
}

/// Progress sink emitting structured NDJSON `progress` frames on stdout.
#[derive(Debug, Default)]
pub struct JsonStreamSink;

impl JsonStreamSink {
    pub fn new() -> Self {
        Self
    }
}

impl EventSink for JsonStreamSink {
    fn emit(&self, event: ProgressEvent) {
        emit_progress(&event);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_single_line_ndjson_with_type_and_data() {
        let mut buf = Vec::new();
        write_frame_to(
            &mut buf,
            "progress",
            &ProgressEvent {
                kind: "download".to_string(),
                id: "default".to_string(),
                step: "download".to_string(),
                message: "line1\nline2 \"quoted\"".to_string(),
                progress: Some(42),
                downloaded: Some(1024),
                total: Some(2048),
            },
        )
        .expect("write progress frame");
        write_frame_to(
            &mut buf,
            "diagnostic",
            &Diagnostic {
                level: "warn",
                target: "astr_cli_lib::download",
                message: "fallback to mirror\n",
            },
        )
        .expect("write diagnostic frame");
        write_frame_to(&mut buf, "result", &serde_json::json!({"ok": true}))
            .expect("write result frame");

        let text = String::from_utf8(buf).expect("utf8");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "embedded newlines must be escaped: {text}");

        let first: serde_json::Value = serde_json::from_str(lines[0]).expect("progress json");
        assert_eq!(first["type"], "progress");
        assert_eq!(first["data"]["progress"], 42);
        assert_eq!(first["data"]["message"], "line1\nline2 \"quoted\"");

        let second: serde_json::Value = serde_json::from_str(lines[1]).expect("diag json");
        assert_eq!(second["type"], "diagnostic");
        assert_eq!(second["data"]["level"], "warn");

        let third: serde_json::Value = serde_json::from_str(lines[2]).expect("result json");
        assert_eq!(
            third,
            serde_json::json!({"type": "result", "data": {"ok": true}})
        );
    }

    #[test]
    fn error_frame_matches_json_error_payload() {
        let err = AppError::instance_not_found("default");
        let mut buf = Vec::new();
        write_frame_to(&mut buf, "error", &err).expect("write error frame");
        let v: serde_json::Value = serde_json::from_slice(&buf).expect("error json");
        assert_eq!(v["type"], "error");
        assert_eq!(v["data"]["code"], 3);
        assert_eq!(v["data"]["kind"], "instance_not_found");
        assert_eq!(v["data"]["payload"]["id"], "default");
    }
}
