//! Per-instance log capture, size-based rotation, ring buffer, and offline reads.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tokio::sync::broadcast;

use crate::error::{AppError, Result};
use crate::ipc::protocol::LogLine;
use crate::sync::lock_mutex_recover;

const RING_CAPACITY: usize = 2000;

struct LogFileState {
    file: File,
    current_bytes: u64,
}

struct InstanceLog {
    file: LogFileState,
    log_dir: PathBuf,
    ring: VecDeque<LogLine>,
    tx: broadcast::Sender<LogLine>,
}

/// Thread-safe log sink shared by stdout/stderr reader tasks and IPC handlers.
#[derive(Default)]
pub struct LogHub {
    inner: Mutex<BTreeMap<String, InstanceLog>>,
}

impl LogHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn append(
        &self,
        log_dir: &Path,
        instance_id: &str,
        stream: &str,
        message: &str,
        max_bytes: u64,
        keep_files: usize,
    ) -> Result<LogLine> {
        let timestamp = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let line = LogLine {
            timestamp,
            stream: stream.to_string(),
            message: message.to_string(),
            replay: false,
        };

        let mut guard = lock_mutex_recover(&self.inner, "LogHub.inner");
        let needs_init = match guard.get(instance_id) {
            Some(existing) => existing.log_dir != log_dir,
            None => true,
        };
        if needs_init {
            let file_state = open_log_file(log_dir)?;
            let (tx, _) = broadcast::channel(1024);
            guard.insert(
                instance_id.to_string(),
                InstanceLog {
                    file: file_state,
                    log_dir: log_dir.to_path_buf(),
                    ring: preload_ring(log_dir),
                    tx,
                },
            );
        }

        if let Some(entry) = guard.get_mut(instance_id) {
            write_line(
                &mut entry.file,
                log_dir,
                instance_id,
                &line,
                max_bytes,
                keep_files,
            )?;
            if entry.ring.len() >= RING_CAPACITY {
                entry.ring.pop_front();
            }
            entry.ring.push_back(line.clone());
            let _ = entry.tx.send(line.clone());
        }

        Ok(line)
    }

    /// Subscribe, creating the log state if the instance has not logged yet.
    pub fn subscribe_or_init(
        &self,
        log_dir: &Path,
        instance_id: &str,
    ) -> Result<broadcast::Receiver<LogLine>> {
        let mut guard = lock_mutex_recover(&self.inner, "LogHub.inner");
        if !guard.contains_key(instance_id) {
            let file = open_log_file(log_dir)?;
            let (tx, rx) = broadcast::channel(1024);
            guard.insert(
                instance_id.to_string(),
                InstanceLog {
                    file,
                    log_dir: log_dir.to_path_buf(),
                    ring: preload_ring(log_dir),
                    tx,
                },
            );
            return Ok(rx);
        }
        guard
            .get(instance_id)
            .map(|entry| entry.tx.subscribe())
            .ok_or_else(|| AppError::other("Log subscription failed"))
    }

    pub fn tail_in_memory(&self, instance_id: &str, count: usize) -> Option<Vec<LogLine>> {
        let guard = lock_mutex_recover(&self.inner, "LogHub.inner");
        guard.get(instance_id).map(|entry| {
            let skip = entry.ring.len().saturating_sub(count);
            entry
                .ring
                .iter()
                .skip(skip)
                .cloned()
                .map(|mut l| {
                    l.replay = true;
                    l
                })
                .collect()
        })
    }
}

pub fn log_file_path(log_dir: &Path) -> PathBuf {
    log_dir.join("core.log")
}

/// Seed a fresh in-memory ring with the on-disk tail so `tail_in_memory` is
/// consistent with `read_logs_from_disk` from the moment the entry exists
/// (daemon restart, or first subscription before any append this process).
fn preload_ring(log_dir: &Path) -> VecDeque<LogLine> {
    match read_logs_from_disk(log_dir, RING_CAPACITY) {
        Ok(lines) => lines.into_iter().collect(),
        Err(err) => {
            log::warn!(
                "Failed to preload log ring for {}: {err}",
                log_dir.display()
            );
            VecDeque::with_capacity(RING_CAPACITY)
        }
    }
}

fn open_log_file(log_dir: &Path) -> Result<LogFileState> {
    fs::create_dir_all(log_dir).map_err(|e| {
        AppError::io(format!(
            "Failed to create log dir {}: {e}",
            log_dir.display()
        ))
    })?;
    let path = log_file_path(log_dir);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| AppError::io(format!("Failed to open log file {}: {e}", path.display())))?;
    let current_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    Ok(LogFileState {
        file,
        current_bytes,
    })
}

fn format_line(line: &LogLine) -> String {
    format!("{} [{}] {}\n", line.timestamp, line.stream, line.message)
}

fn write_line(
    state: &mut LogFileState,
    log_dir: &Path,
    instance_id: &str,
    line: &LogLine,
    max_bytes: u64,
    keep_files: usize,
) -> Result<()> {
    let formatted = format_line(line);
    if max_bytes > 0
        && state.current_bytes > 0
        && state.current_bytes + formatted.len() as u64 > max_bytes
    {
        rotate_logs(state, log_dir, instance_id, keep_files)?;
    }
    state
        .file
        .write_all(formatted.as_bytes())
        .map_err(|e| AppError::io(format!("Failed to write log for {instance_id}: {e}")))?;
    let _ = state.file.flush();
    state.current_bytes += formatted.len() as u64;
    Ok(())
}

fn rotate_logs(
    state: &mut LogFileState,
    log_dir: &Path,
    _instance_id: &str,
    keep_files: usize,
) -> Result<()> {
    let _ = state.file.flush();
    let current = log_file_path(log_dir);

    if keep_files == 0 {
        let _ = fs::remove_file(&current);
    } else {
        let oldest = log_dir.join(format!("core.log.{keep_files}"));
        let _ = fs::remove_file(&oldest);
        for idx in (1..keep_files).rev() {
            let src = log_dir.join(format!("core.log.{idx}"));
            let dst = log_dir.join(format!("core.log.{}", idx + 1));
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        if current.exists() {
            fs::rename(&current, log_dir.join("core.log.1")).map_err(|e| {
                AppError::io(format!("Failed to rotate log {}: {e}", current.display()))
            })?;
        }
    }

    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&current)
        .map_err(|e| AppError::io(format!("Failed to recreate log {}: {e}", current.display())))?;
    state.file = file;
    state.current_bytes = 0;
    Ok(())
}

/// Parse a persisted log line (`<rfc3339> [<stream>] <message>`).
pub fn parse_persisted_line(raw: &str) -> LogLine {
    let raw = raw.trim_end_matches(['\r', '\n']);
    if let Some((ts, rest)) = raw.split_once(" [")
        && let Some((stream, msg)) = rest.split_once("] ")
    {
        return LogLine {
            timestamp: ts.to_string(),
            stream: stream.to_string(),
            message: msg.to_string(),
            replay: true,
        };
    }
    LogLine {
        timestamp: String::new(),
        stream: "stdout".to_string(),
        message: raw.to_string(),
        replay: true,
    }
}

/// Read the last `count` lines directly from disk (oldest rotated file → newest).
/// Used both by the daemon for cold instances and by `astr instance logs` when the
/// daemon is not running.
pub fn read_logs_from_disk(log_dir: &Path, count: usize) -> Result<Vec<LogLine>> {
    if !log_dir.exists() || count == 0 {
        return Ok(Vec::new());
    }

    let mut files: Vec<(u32, PathBuf)> = Vec::new();
    for entry in fs::read_dir(log_dir)
        .map_err(|e| AppError::io(format!("Failed to read log dir {}: {e}", log_dir.display())))?
    {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == "core.log" {
            files.push((u32::MAX, entry.path()));
        } else if let Some(idx) = name
            .strip_prefix("core.log.")
            .and_then(|s| s.parse::<u32>().ok())
        {
            files.push((idx, entry.path()));
        }
    }

    // Oldest rotated file first (highest index), active `core.log` (`u32::MAX`) last.
    files.sort_by_key(|f| f.0);

    let mut ring: VecDeque<LogLine> = VecDeque::new();
    for (_, path) in files {
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                log::warn!("Failed to open log file {}: {e}", path.display());
                continue;
            }
        };
        for line in BufReader::new(file).lines() {
            let Ok(raw) = line else { break };
            if raw.trim().is_empty() {
                continue;
            }
            if ring.len() >= count {
                ring.pop_front();
            }
            ring.push_back(parse_persisted_line(&raw));
        }
    }

    Ok(ring.into_iter().collect())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_persisted_lines() {
        let line = parse_persisted_line("2026-12-12T10:00:00+08:00 [stderr] boom");
        assert_eq!(line.timestamp, "2026-12-12T10:00:00+08:00");
        assert_eq!(line.stream, "stderr");
        assert_eq!(line.message, "boom");
    }

    #[test]
    fn rotation_and_offline_tail_work() {
        let temp = tempfile::tempdir().expect("tempdir");
        let log_dir = temp.path().join("logs");
        let hub = LogHub::new();

        for i in 0..50 {
            let msg = format!("line-{i}-{}", "x".repeat(40));
            hub.append(&log_dir, "default", "stdout", &msg, 256, 3)
                .expect("append");
        }

        let tail = read_logs_from_disk(&log_dir, 5).expect("read disk");
        assert_eq!(tail.len(), 5);
        assert!(tail.last().expect("last").message.starts_with("line-49-"));
        assert!(log_dir.join("core.log.1").exists());
    }
}
