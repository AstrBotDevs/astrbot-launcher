//! Child process spawning, output capture, readiness detection, and desktop
//! WebUI validation fallback.

mod desktop;

use crate::runtime::spec::matches_marker;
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

use super::child::DirectChild;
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
    // Dropping the job guard triggers KILL_ON_JOB_CLOSE on Windows.
    #[cfg(target_os = "windows")]
    drop(failed._job_guard);
    let result = failed
        .child
        .kill_and_wait(DESKTOP_FALLBACK_EXIT_TIMEOUT)
        .await;
    for task in failed.reader_tasks {
        task.abort();
    }
    result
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
    #[cfg(unix)]
    let spawn_lock =
        crate::locking::FileLock::try_acquire(&sup.paths, &format!("core-{}", spec.instance_id))?;
    #[cfg(unix)]
    spawn_lock.guard_child(cmd.as_std_mut())?;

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

    // The child has acquired its own POSIX lock before exec.
    drop(cmd);
    #[cfg(unix)]
    drop(spawn_lock);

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

    let child = DirectChild::track(child);
    let (startup_tx, mut startup_rx) = mpsc::unbounded_channel::<StartupSignal>();
    let validation_failed = Arc::new(AtomicBool::new(false));
    let mut reader_tasks = Vec::new();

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
                                    &child,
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
                _ = child.wait() => {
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
        child,
        _job_guard: job_guard,
        reader_tasks,
    };

    match wait_outcome {
        WaitResult::Ready => Ok(AttemptOutcome::Started(Box::new(RunningProcess {
            pid,
            child: Some(failed_attempt.child),
            executable_path,
            allowed_executables: spec.allowed_executables.clone(),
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
            terminate_failed_attempt(failed_attempt).await?;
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
            terminate_failed_attempt(failed_attempt).await?;
            Err(AppError::startup_timeout())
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
    child: DirectChild,
    _job_guard: proc::JobGuard,
    reader_tasks: Vec<JoinHandle<()>>,
}
