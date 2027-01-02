//! `astr daemon` subcommands: serve, status, start, stop.

use std::time::Duration;

use clap::Subcommand;

use astr_cli_lib::daemon;
use astr_cli_lib::error::Result;
use astr_cli_lib::ipc::DaemonClient;
use astr_cli_lib::ops::daemon_health;

use super::super::context::CliContext;
use super::super::output::{emit_ok, emit_result};

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum DaemonCommand {
    /// Run the daemon in the foreground (normally auto-spawned on demand).
    Serve {
        /// Started by the OS login autostart entry (log to file, hide console).
        #[arg(long)]
        from_autostart: bool,
    },
    /// Show daemon status and protocol version.
    Status,
    /// Ask the daemon to stop all managed instances and exit.
    Stop,
    /// Start the daemon if it is not already running.
    Start,
}

pub async fn daemon_cmd(ctx: &CliContext, cmd: DaemonCommand) -> Result<i32> {
    match cmd {
        DaemonCommand::Serve { from_autostart } => {
            if from_autostart {
                init_autostart_logging(ctx)?;
            }
            // `serve` re-runs the shared init (legacy import + context build)
            // from the resolved data root, so nothing is duplicated here.
            daemon::serve(ctx.paths.clone()).await?;
        }
        DaemonCommand::Status => {
            let info = daemon_health(&ctx.paths).await;
            emit_result(ctx, &info, |i| {
                if i.health == astr_cli_lib::ipc::protocol::DaemonHealth::Healthy {
                    println!(
                        "Daemon is running (pid: {:?}, version: {:?})",
                        i.pid, i.daemon_version
                    );
                } else {
                    println!("Daemon is not running.");
                }
                println!("Socket: {}", i.socket_name);
            })?;
        }
        DaemonCommand::Stop => {
            let stopped = daemon::stop_daemon(&ctx.paths, Duration::from_secs(15)).await?;
            if stopped {
                emit_ok(ctx, "daemon_stop", serde_json::json!({ "stopped": true }))?;
            } else {
                emit_ok(
                    ctx,
                    "daemon_stop",
                    serde_json::json!({ "stopped": false, "reason": "not_running" }),
                )?;
            }
        }
        DaemonCommand::Start => {
            let mut client = DaemonClient::ensure_running(&ctx.paths).await?;
            let info = client.ping().await?;
            emit_result(ctx, &info, |i| {
                println!("Daemon is running (pid: {:?}).", i.pid);
            })?;
        }
    }
    Ok(0)
}

fn init_autostart_logging(ctx: &CliContext) -> Result<()> {
    #[cfg(target_os = "windows")]
    daemon::autostart::hide_console_window();

    ctx.paths.ensure_dirs()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ctx.paths.daemon_log_file())
        .map_err(|e| {
            astr_cli_lib::error::AppError::io(format!("Failed to open daemon log file: {e}"))
        })?;
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    builder.target(env_logger::Target::Pipe(Box::new(file)));
    let _ = builder.try_init();
    Ok(())
}
