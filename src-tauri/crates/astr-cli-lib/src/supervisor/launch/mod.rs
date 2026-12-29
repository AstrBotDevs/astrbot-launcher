//! Child process spawning, output capture, readiness detection, and desktop
//! WebUI validation fallback.

mod desktop;

use crate::runtime::spec::matches_marker;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::error::{AppError, Result};
use crate::proc;
use crate::progress::{EventSink, ProgressEvent};
use crate::runtime::spec::LaunchSpec;

use super::state::{RunningProcess, Supervisor, resolve_child_executable_path};
use desktop::{DesktopConfirmation, confirm_desktop_startup};

const DESKTOP_FALLBACK_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn launch_with_fallback(
    sup: &Arc<Supervisor>,
    spec: &LaunchSpec,
    wait: bool,
    stop_rx: &mut watch::Receiver<bool>,
    events: &dyn EventSink,
) -> Result<RunningProcess> {
    if spec.desktop_session_secret.is_some() {
        match spawn_attempt(
            sup,
            spec,
            spec.desktop_session_secret.clone(),
            wait,
            stop_rx,
        )
        .await?
        {
            AttemptOutcome::Started(process) => return Ok(*process),
            AttemptOutcome::DesktopValidationFailed(failed) => {
                log::warn!(
                    "Instance {} WebUI validation failed in desktop-managed mode; retrying in standard mode",
                    spec.instance_id
                );
                terminate_failed_attempt(failed).await?;
                events.emit(ProgressEvent {
                    kind: "deploy".to_string(),
                    id: spec.instance_id.clone(),
                    step: "start".to_string(),
                    message: "WebUI version mismatch detected; starting in compatibility mode"
                        .to_string(),
                    progress: None,
                    downloaded: None,
                    total: None,
                });
            }
        }
    }

    match spawn_attempt(sup, spec, None, wait, stop_rx).await? {
        AttemptOutcome::Started(process) => Ok(*process),
        AttemptOutcome::DesktopValidationFailed(failed) => {
            terminate_failed_attempt(failed).await?;
            Err(AppError::process(
                "Unexpected desktop WebUI validation failure in standard mode",
            ))
        }
    }
}

async fn terminate_failed_attempt(failed: FailedAttempt) -> Result<()> {
    let FailedAttempt {
        pid,
        executable_path,
        allowed_executables,
        mut exit_rx,
        _job_guard,
        reader_tasks,
    } = failed;
    // Dropping the job guard triggers KILL_ON_JOB_CLOSE on Windows.
    #[cfg(target_os = "windows")]
    drop(_job_guard);

    let killed = if proc::can_signal_expected_process(pid, &allowed_executables) {
        if let Err(e) = proc::force_kill(pid, &executable_path, &allowed_executables).await {
            log::warn!("Failed to kill failed startup attempt (PID {pid}): {e}");
        }
        true
    } else {
        false
    };

    let wait_timeout = if killed || cfg!(target_os = "windows") {
        DESKTOP_FALLBACK_EXIT_TIMEOUT
    } else {
        Duration::from_millis(200)
    };

    let wait_result = tokio::time::timeout(wait_timeout, async {
        while !*exit_rx.borrow() {
            if exit_rx.changed().await.is_err() {
                break;
            }
        }
    })
    .await;

    for task in reader_tasks {
        task.abort();
    }

    if wait_result.is_err() && proc::is_expected_process_alive(pid, &executable_path) {
        return Err(AppError::process(format!(
            "Failed attempt process (PID {pid}) remained alive before fallback"
        )));
    }
    Ok(())
}

async fn spawn_attempt(
    sup: &Arc<Supervisor>,
    spec: &LaunchSpec,
    desktop_session_secret: Option<String>,
    wait_ready: bool,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<AttemptOutcome> {
    let desktop_managed = desktop_session_secret.is_some();
    let mut cmd = tokio::process::Command::from(spec.command(desktop_session_secret.as_deref()));
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    proc::configure_spawn(&mut cmd);

    // Create the kill-on-close job BEFORE spawning so the child can be
    // assigned the instant it exists — the spawn→assign gap is the only
    // unguarded window. A creation failure aborts before any process exists.
    let job_guard = proc::JobGuard::new()?;

    let mut child = cmd.spawn().map_err(|e| {
        AppError::process(format!(
            "Failed to spawn instance {}: {e}",
            spec.instance_id
        ))
    })?;

    // Assignment must succeed before this attempt may run; there is no
    // unprotected fallback mode. The tokio child wrapper exposes only the
    // raw process handle (never the std child), so assign through it —
    // no PID reopen, no PID-reuse identity risk.
    #[cfg(target_os = "windows")]
    if let Err(e) = (|| {
        let raw = child
            .raw_handle()
            .ok_or_else(|| AppError::process("spawned child process handle unavailable"))?;
        job_guard.assign_handle(raw)
    })() {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Err(e);
    }

    let pid = child
        .id()
        .ok_or_else(|| AppError::process("Failed to get spawned process ID"))?;

    let executable_path = match resolve_child_executable_path(&mut child, pid).await {
        Ok(path) => path,
        Err(e) => return Err(e),
    };

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::process("Failed to capture stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::process("Failed to capture stderr"))?;

    let (exit_tx, exit_rx) = watch::channel(false);
    let (startup_tx, mut startup_rx) = mpsc::unbounded_channel::<StartupSignal>();
    let validation_failed = Arc::new(AtomicBool::new(false));
    let mut reader_tasks = Vec::new();

    // Notify waiters the instant the child vanishes; the exit details
    // themselves are intentionally not tracked.
    {
        reader_tasks.push(tokio::spawn(async move {
            let _ = child.wait().await;
            exit_tx.send_replace(true);
        }));
    }

    // Stderr reader.
    {
        let sup = Arc::clone(sup);
        let instance_id = spec.instance_id.clone();
        let log_dir = spec.log_dir.clone();
        let (max_b, keep) = (spec.log_max_bytes, spec.log_keep_files);
        let tx = startup_tx.clone();
        let failed_flag = Arc::clone(&validation_failed);
        let markers = spec.desktop_validation_failure_markers.clone();
        reader_tasks.push(tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut sent = false;
            while let Ok(Some(line)) = lines.next_line().await {
                let is_validation_failure = desktop_managed && matches_marker(&line, &markers);
                if is_validation_failure {
                    failed_flag.store(true, Ordering::Release);
                    if !sent {
                        let _ = tx.send(StartupSignal::DesktopValidationFailed);
                        sent = true;
                    }
                }
                let _ = sup
                    .logs
                    .append(&log_dir, &instance_id, "stderr", &line, max_b, keep);
            }
        }));
    }

    // Stdout reader: readiness markers + validation failure.
    {
        let sup = Arc::clone(sup);
        let instance_id = spec.instance_id.clone();
        let log_dir = spec.log_dir.clone();
        let (max_b, keep) = (spec.log_max_bytes, spec.log_keep_files);
        let tx = startup_tx.clone();
        let failed_flag = Arc::clone(&validation_failed);
        let markers = spec.desktop_validation_failure_markers.clone();
        let startup_markers = spec.startup_markers.clone();
        reader_tasks.push(tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut startup_sent = false;
            let mut fallback_sent = false;
            while let Ok(Some(line)) = lines.next_line().await {
                if desktop_managed && matches_marker(&line, &markers) {
                    failed_flag.store(true, Ordering::Release);
                    if !fallback_sent {
                        let _ = tx.send(StartupSignal::DesktopValidationFailed);
                        fallback_sent = true;
                    }
                }
                if !startup_sent && matches_marker(&line, &startup_markers) {
                    if failed_flag.load(Ordering::Acquire) {
                        if !fallback_sent {
                            let _ = tx.send(StartupSignal::DesktopValidationFailed);
                            fallback_sent = true;
                        }
                    } else {
                        let _ = tx.send(StartupSignal::Started);
                    }
                    startup_sent = true;
                }
                let _ = sup
                    .logs
                    .append(&log_dir, &instance_id, "stdout", &line, max_b, keep);
            }
        }));
    }

    // Keep one sender alive so `startup_rx` doesn't close prematurely.
    let _startup_tx_guard = startup_tx;

    let timeout = tokio::time::sleep(Duration::from_secs(spec.startup_timeout_secs.max(1)));
    tokio::pin!(timeout);

    let wait_outcome = if !wait_ready {
        if *stop_rx.borrow() {
            WaitResult::Cancelled
        } else {
            WaitResult::Ready
        }
    } else {
        loop {
            tokio::select! {
                biased;
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break WaitResult::Cancelled;
                    }
                }
                signal = startup_rx.recv() => {
                    match signal {
                        None => break WaitResult::EarlyExit("Startup log stream closed unexpectedly".to_string()),
                        Some(StartupSignal::DesktopValidationFailed) => break WaitResult::ValidationFailed,
                        Some(StartupSignal::Started) => {
                            if desktop_managed {
                                match confirm_desktop_startup(
                                    &validation_failed,
                                    &mut startup_rx,
                                    stop_rx,
                                    &exit_rx,
                                ).await {
                                    DesktopConfirmation::Confirmed => break WaitResult::Ready,
                                    DesktopConfirmation::ValidationFailed => break WaitResult::ValidationFailed,
                                    DesktopConfirmation::Cancelled => break WaitResult::Cancelled,
                                    DesktopConfirmation::ExitedEarly => break WaitResult::EarlyExit(
                                        "Instance exited before startup completed".to_string(),
                                    ),
                                }
                            } else {
                                break WaitResult::Ready;
                            }
                        }
                    }
                }
                _ = wait_for_exit(&exit_rx) => {
                    break WaitResult::EarlyExit(
                        "Instance exited before startup completed".to_string(),
                    );
                }
                _ = &mut timeout => break WaitResult::TimedOut,
            }
        }
    };

    let stop_requested = *stop_rx.borrow();
    let failed_attempt = FailedAttempt {
        pid,
        executable_path,
        allowed_executables: spec.allowed_executables.clone(),
        exit_rx,
        _job_guard: job_guard,
        reader_tasks,
    };

    match wait_outcome {
        WaitResult::Ready => Ok(AttemptOutcome::Started(Box::new(RunningProcess {
            pid,
            executable_path: failed_attempt.executable_path,
            allowed_executables: failed_attempt.allowed_executables,
            shutdown_timeout_secs: spec.shutdown_timeout_secs,
            ctrlc_helper_exe: spec.ctrlc_helper_exe.clone(),
            desktop_session_secret,
            _job_guard: failed_attempt._job_guard,
            alive_failure_count: 0,
            next_alive_check_at: None,
        }))),
        WaitResult::ValidationFailed => Ok(AttemptOutcome::DesktopValidationFailed(failed_attempt)),
        WaitResult::Cancelled => {
            terminate_failed_attempt(failed_attempt).await?;
            Err(AppError::process(format!(
                "Startup of instance {} cancelled",
                spec.instance_id
            )))
        }
        WaitResult::EarlyExit(detail) => {
            for task in failed_attempt.reader_tasks {
                task.abort();
            }
            if stop_requested {
                Err(AppError::process(format!(
                    "Startup of instance {} cancelled",
                    spec.instance_id
                )))
            } else {
                Err(AppError::process(detail))
            }
        }
        WaitResult::TimedOut => {
            log::error!(
                "Instance {} startup timed out after {}s",
                spec.instance_id,
                spec.startup_timeout_secs
            );
            if proc::can_signal_expected_process(pid, &spec.allowed_executables) {
                let _ = proc::force_kill(
                    pid,
                    &failed_attempt.executable_path,
                    &spec.allowed_executables,
                )
                .await;
            }
            for task in failed_attempt.reader_tasks {
                task.abort();
            }
            Err(AppError::startup_timeout())
        }
    }
}

pub(super) async fn wait_for_exit(rx: &watch::Receiver<bool>) {
    let mut rx = rx.clone();
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

enum WaitResult {
    Ready,
    ValidationFailed,
    Cancelled,
    EarlyExit(String),
    TimedOut,
}

pub(super) enum StartupSignal {
    Started,
    DesktopValidationFailed,
}

enum AttemptOutcome {
    Started(Box<RunningProcess>),
    DesktopValidationFailed(FailedAttempt),
}

struct FailedAttempt {
    pid: u32,
    executable_path: PathBuf,
    allowed_executables: Vec<PathBuf>,
    exit_rx: watch::Receiver<bool>,
    _job_guard: proc::JobGuard,
    reader_tasks: Vec<JoinHandle<()>>,
}
