//! Foreground execution (`astr run`) for systemd, Docker, and scripts.
//!
//! Runs AstrBot Core directly without the daemon: inherits stdio, forwards
//! termination signals, propagates the child's exit code, and mutually
//! excludes daemon-managed runs of the same instance. The run registers
//! nothing globally — its exclusive per-instance lock *is* its presence
//! signal (surfacing as `busy` in status aggregation).
//!
//! Process-tree lifecycle: on Windows the child is assigned to a
//! kill-on-close Job Object for the whole run, so an abnormal `astr run`
//! exit (crash, forced termination) cannot leave a residual Core or
//! descendant tree behind; on Unix the child leads its own process group
//! and signals are delivered with `killpg`. Normal shutdown stays graceful:
//! the job cascade is only the final safety net, never the stop mechanism.

use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::context::AppContext;
use crate::error::{AppError, ErrorKind, Result};
use crate::ipc::DaemonClient;
use crate::locking::FileLock;
use crate::proc;
use crate::runtime::preflight::prepare_launch_spec;

use super::spec::LaunchSpec;

pub async fn run_foreground(
    ctx: &AppContext,
    instance_id: &str,
    skip_preflight: bool,
) -> Result<i32> {
    crate::config::validate_instance_id(instance_id)?;
    // Held for the whole run: this lock is the *only* registration a
    // foreground run needs. Any conflicting operation (another `astr run`,
    // `instance start`, delete/upgrade/repair/restore/...) fails to claim it.
    let _instance_lock = FileLock::try_acquire(&ctx.paths, &format!("instance-{instance_id}"))
        .map_err(|e| {
            if e.kind() == ErrorKind::InstanceBusy {
                AppError::instance_busy(
                    instance_id,
                    format!("Instance '{instance_id}' is busy: {e}"),
                )
            } else {
                e
            }
        })?;

    // Mutual exclusion with daemon-managed instances (never auto-start daemon here).
    if let Some((mut client, _)) = DaemonClient::checked_session(&ctx.paths).await? {
        let states = client.status(Some(instance_id)).await?;
        if let Some(info) = states.first()
            && info.state != crate::instance::types::InstanceState::Stopped
        {
            return Err(AppError::instance_running(instance_id));
        }
    }

    crate::instance::crud::ensure_instance_version(ctx, instance_id).await?;

    let mut spec = prepare_launch_spec(ctx, instance_id, ctx.sink(), !skip_preflight).await?;
    crate::runtime::preflight::finalize_runtime_port(&mut spec).await?;
    ctx.paths.probe_writable()?;

    let mut cmd = build_foreground_command(&spec);
    // Create the kill-on-close job BEFORE spawning: a creation failure aborts
    // here (before any process exists, with the RAII lock still held), and
    // the child can be assigned the instant it exists. The residual
    // spawn→assign window is the only unguarded interval — nothing about this
    // is atomic, and descendants spawned by the child *after* the assignment
    // join the job automatically (this also makes Core self-restart safe).
    #[cfg(target_os = "windows")]
    let job_guard = proc::JobGuard::new()?;

    let mut child = cmd.spawn().map_err(|e| {
        AppError::process(format!(
            "Failed to spawn foreground instance {instance_id}: {e}"
        ))
    })?;

    // Assignment must succeed before the run may proceed; there is no
    // unprotected fallback mode. On failure: kill, reap, release (RAII), error.
    #[cfg(target_os = "windows")]
    if let Err(e) = job_guard.assign_child(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }

    let pid = child.id();

    let executable =
        proc::resolve_process_executable_path(pid).unwrap_or_else(|| spec.program.clone());

    log::info!("Foreground instance {instance_id} running (PID {pid})");

    let exit_code =
        wait_with_signal_forwarding(&mut child, pid, &executable, &spec, ctx.paths.root()).await?;

    // Run finished (gracefully or not). The job cascade is the final safety
    // net for anything the child tree left behind; it fires before the
    // instance lock is released (the guard is declared after the lock, so it
    // drops first).
    #[cfg(target_os = "windows")]
    drop(job_guard);
    Ok(exit_code)
}

fn build_foreground_command(spec: &LaunchSpec) -> std::process::Command {
    let mut cmd = spec.command(spec.desktop_session_secret.as_deref());
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Isolate process group so we can forward signals to the whole tree.
        cmd.process_group(0);
    }
    cmd
}

async fn wait_with_signal_forwarding(
    child: &mut std::process::Child,
    pid: u32,
    executable: &std::path::Path,
    spec: &LaunchSpec,
    data_root: &std::path::Path,
) -> Result<i32> {
    #[cfg(unix)]
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|e| AppError::process(format!("Failed to install SIGINT handler: {e}")))?;
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| AppError::process(format!("Failed to install SIGTERM handler: {e}")))?;
    #[cfg(target_os = "windows")]
    let _ = data_root; // Unix-only: graceful_shutdown options need the data root.

    let shutdown_timeout = Duration::from_secs(spec.shutdown_timeout_secs.max(1));

    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| AppError::process(format!("Failed to poll child exit: {e}")))?
        {
            return Ok(exit_status_code(&status));
        }

        tokio::select! {
            _ = async {
                #[cfg(unix)]
                tokio::select! {
                    _ = sigint.recv() => {},
                    _ = sigterm.recv() => {},
                }
                #[cfg(not(unix))]
                {
                    let _ = tokio::signal::ctrl_c().await;
                }
            } => {
                if !proc::can_signal_expected_process(pid, &spec.allowed_executables) {
                    continue;
                }
                // Foreground children share our console, so the Ctrl+C that woke
                // this branch already reached the child directly; the broadcast
                // only covers the edge where the event fired before the child
                // attached its handler. Foreground runs are not daemon-managed,
                // so the daemon-resolved `__ctrlc` helper cannot be used here.
                #[cfg(target_os = "windows")]
                let _ = proc::broadcast_console_ctrl_c();
                #[cfg(unix)]
                {
                    let options = proc::ShutdownOptions {
                        data_root,
                        helper_exe: None,
                    };
                    let _ = proc::graceful_shutdown(
                        &spec.instance_id,
                        pid,
                        executable,
                        &spec.allowed_executables,
                        &options,
                    )
                    .await;
                }
                let deadline = Instant::now() + shutdown_timeout;
                loop {
                    if let Some(status) = child.try_wait().map_err(|e| AppError::process(e.to_string()))? {
                        return Ok(exit_status_code(&status));
                    }
                    if Instant::now() >= deadline {
                        let _ = proc::force_kill(pid, executable, &spec.allowed_executables).await;
                        let status = child.wait().map_err(|e| AppError::process(e.to_string()))?;
                        return Ok(exit_status_code(&status));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
}

#[cfg(unix)]
fn exit_status_code(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
}

#[cfg(not(unix))]
fn exit_status_code(status: &std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}
