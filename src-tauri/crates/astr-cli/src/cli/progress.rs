//! Human-readable terminal progress bar rendered on stderr.

use std::io::{IsTerminal as _, Write as _};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use astr_cli_lib::progress::{EventSink, ProgressEvent};
use astr_cli_lib::sync::lock_mutex_recover;

/// Human-readable progress sink writing exclusively to stderr.
///
/// Rendered only in human mode (not `--json`) unless `-q` (`--quiet`) is passed.
pub struct CliProgressSink {
    interactive: bool,
    state: Mutex<RenderState>,
}

#[derive(Debug, Default)]
struct RenderState {
    last_chunk_render: Option<Instant>,
    download_line_active: bool,
    last_step: Option<String>,
}

impl CliProgressSink {
    pub fn new() -> Self {
        Self::with_interactive(std::io::stderr().is_terminal())
    }

    pub fn with_interactive(interactive: bool) -> Self {
        Self {
            interactive,
            state: Mutex::new(RenderState::default()),
        }
    }

    /// Clear an in-place download bar before printing external text (e.g. logs).
    pub fn clear_active_line(&self) {
        if !self.interactive {
            return;
        }
        let mut state = lock_mutex_recover(&self.state, "CliProgressSink.state");
        if state.download_line_active {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[2K");
            let _ = err.flush();
            state.download_line_active = false;
            state.last_chunk_render = None;
        }
    }

    fn emit_interactive(&self, state: &mut RenderState, event: &ProgressEvent) {
        if event.kind == "download" {
            match event.step.as_str() {
                "downloading" => {
                    let now = Instant::now();
                    if let Some(prev) = state.last_chunk_render
                        && now.duration_since(prev) < Duration::from_millis(100)
                    {
                        return;
                    }
                    state.last_chunk_render = Some(now);
                    state.download_line_active = true;
                    state.last_step = Some(event.step.clone());
                    let line = format_download_line(event);
                    let mut err = std::io::stderr().lock();
                    let _ = write!(err, "\r\x1b[2K{line}");
                    let _ = err.flush();
                    return;
                }
                "done" | "error" => {
                    let prefix = if event.step == "done" { "✓" } else { "✗" };
                    let mut err = std::io::stderr().lock();
                    let _ = writeln!(err, "\r\x1b[2K  {prefix} {}: {}", event.id, event.message);
                    let _ = err.flush();
                    *state = RenderState::default();
                    return;
                }
                _ => {
                    // "extracting", fallback notices, etc.: overwrite the active
                    // download bar in place and keep the line open for `done`.
                    state.download_line_active = true;
                    state.last_step = Some(event.step.clone());
                    state.last_chunk_render = None;
                    let mut err = std::io::stderr().lock();
                    let _ = write!(err, "\r\x1b[2K  {}: {}", event.id, event.message);
                    let _ = err.flush();
                    return;
                }
            }
        }

        if state.download_line_active {
            // A non-download step arrived while a download bar was still open
            // (e.g. validation or an interrupted transfer): clear the bar line.
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[2K");
            let _ = err.flush();
        }
        *state = RenderState::default();

        // Non-download events carry no percentage (deploy steps report plain
        // messages; download percentages render in the bar above).
        eprintln!("{}", event.message);
    }

    fn emit_non_interactive(&self, state: &mut RenderState, event: &ProgressEvent) {
        if event.kind == "download" && event.step == "downloading" {
            // In piped/CI stderr, print only the start of a download rather
            // than one line per chunk.
            if state.last_step.as_deref() == Some("downloading") {
                return;
            }
            state.last_step = Some("downloading".to_string());
            eprintln!(
                "[downloading] {}: {}",
                event.id,
                format_download_body(event)
            );
            return;
        }

        state.last_step = None;
        if event.kind == "download" {
            eprintln!("[{}] {}: {}", event.step, event.id, event.message);
        } else {
            eprintln!("{}", event.message);
        }
    }
}

impl Default for CliProgressSink {
    fn default() -> Self {
        Self::new()
    }
}

impl EventSink for CliProgressSink {
    fn emit(&self, event: ProgressEvent) {
        let mut state = lock_mutex_recover(&self.state, "CliProgressSink.state");
        if self.interactive {
            self.emit_interactive(&mut state, &event);
        } else {
            self.emit_non_interactive(&mut state, &event);
        }
    }
}

/// Format a single download progress line, supporting both known and unknown
/// `Content-Length` responses.
pub fn format_download_line(event: &ProgressEvent) -> String {
    format!("  {}: {}", event.id, format_download_body(event))
}

fn format_download_body(event: &ProgressEvent) -> String {
    let downloaded = event.downloaded.unwrap_or(0);
    match event.total {
        Some(total) if total > 0 => {
            let pct = event
                .progress
                .unwrap_or_else(|| ((downloaded.min(total) * 100) / total) as u8);
            let bar_width = 20usize;
            let filled = ((usize::from(pct) * bar_width) + 50) / 100;
            let bar: String = std::iter::repeat_n('█', filled)
                .chain(std::iter::repeat_n('░', bar_width - filled))
                .collect();
            format!(
                "[{}] {:>3}% ({} / {})",
                bar,
                pct,
                format_bytes(downloaded),
                format_bytes(total)
            )
        }
        Some(_) => "0 B (unknown size)".to_string(),
        None => format!("{} downloaded", format_bytes(downloaded)),
    }
}

/// Format a byte count using binary units (B, KiB, MiB, GiB, TiB).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn download_event(downloaded: u64, total: Option<u64>, progress: Option<u8>) -> ProgressEvent {
        ProgressEvent {
            kind: "download".to_string(),
            id: "v4.15.0".to_string(),
            step: "downloading".to_string(),
            message: "Downloading".to_string(),
            progress,
            downloaded: Some(downloaded),
            total,
        }
    }

    #[test]
    fn formats_known_length_download_bar() {
        let line = format_download_line(&download_event(
            5 * 1024 * 1024,
            Some(10 * 1024 * 1024),
            Some(49),
        ));
        assert_eq!(
            line,
            "  v4.15.0: [██████████░░░░░░░░░░]  49% (5.00 MiB / 10.0 MiB)"
        );
    }

    #[test]
    fn formats_unknown_length_download_progress() {
        let line = format_download_line(&download_event(1536, None, None));
        assert_eq!(line, "  v4.15.0: 1.50 KiB downloaded");
    }

    #[test]
    fn formats_zero_total_download() {
        let line = format_download_line(&download_event(0, Some(0), Some(0)));
        assert_eq!(line, "  v4.15.0: 0 B (unknown size)");
    }

    #[test]
    fn non_interactive_sink_dedupes_chunks_and_emits_terminal_line() {
        let sink = CliProgressSink::with_interactive(false);
        sink.emit(download_event(0, Some(100), Some(0)));
        sink.emit(download_event(50, Some(100), Some(49)));
        sink.emit(download_event(100, Some(100), Some(99)));
        sink.emit(ProgressEvent {
            kind: "download".to_string(),
            id: "v4.15.0".to_string(),
            step: "done".to_string(),
            message: "Download complete".to_string(),
            progress: Some(100),
            downloaded: Some(100),
            total: Some(100),
        });
        let state = lock_mutex_recover(&sink.state, "state");
        assert!(state.last_step.is_none());
        assert!(!state.download_line_active);
    }
}
