//! Supervise a foreground SDK Runner independently of the Core daemon.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use astr_cli_lib::dev::{TOKEN, inspect, prepare_runner, project_root};
use astr_cli_lib::error::{AppError, Result};
use astr_cli_lib::proc;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tokio::process::{Child, Command};

use super::target::{self, Endpoint, Target};
use crate::cli::context::{CliContext, OutputFormat};
use crate::cli::{json_stream, output};

#[derive(Debug, clap::Args)]
pub struct RunArgs {
    /// Plugin root (default: nearest ancestor with metadata.yaml).
    #[arg(long)]
    project: Option<PathBuf>,
    /// Use the matching Runner registration of a managed local instance.
    /// Registration, grants and instance restarts need interactive confirmation.
    #[arg(long)]
    instance: Option<String>,
    /// Local WebSocket port (default: 6196 or the registered instance port).
    /// Without --instance, set ASTRBOT_RUNNER_TOKEN to require authentication.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
}

fn note(ctx: &CliContext, message: &str) {
    if !ctx.quiet {
        match ctx.format {
            OutputFormat::JsonStream => json_stream::emit_diagnostic("info", "plugin", message),
            OutputFormat::Human => eprintln!("{message}"),
            OutputFormat::Json => {}
        }
    }
}

pub(super) async fn run(ctx: &CliContext, args: RunArgs) -> Result<i32> {
    let root = project_root(args.project.as_deref())?;
    let report = inspect(ctx, &root, false, None).await?;
    if report["ok"] != true {
        return super::finish(ctx, "dev_run", report);
    }
    for d in report["diagnostics"].as_array().into_iter().flatten() {
        if ctx.format == OutputFormat::JsonStream {
            json_stream::write_value_frame("diagnostic", d);
        } else if !ctx.quiet {
            eprintln!("{}", super::diagnostic(d));
        }
    }
    let target = target::resolve(ctx, &root, &report, args.instance.as_deref(), args.port).await?;
    if let Endpoint::Listen(addr) = target.endpoint {
        proc::check_port_available(&addr.ip().to_string(), addr.port()).await?;
    }
    note(ctx, "Preparing plugin environment…");
    let python = prepare_runner(
        ctx,
        &root,
        &report,
        matches!(target.endpoint, Endpoint::Listen(_)),
    )
    .await?;
    supervise(ctx, &python, &root, &target).await
}

async fn supervise(ctx: &CliContext, python: &Path, root: &Path, target: &Target) -> Result<i32> {
    let mut cmd = Command::new(python);
    cmd.current_dir(root)
        .args(["-I", "-u", "-X", "utf8", "-m", "astrbot_plugin.runtime"])
        .env_remove(TOKEN);
    match &target.endpoint {
        Endpoint::Listen(address) => {
            cmd.arg("--ws-listen").arg(address.to_string());
        }
        Endpoint::Connect(url) => {
            cmd.arg("--ws").arg(url);
        }
    }
    if let Some(secret) = target.token.as_deref() {
        cmd.env(TOKEN, secret);
    }
    cmd.arg("--plugin-root")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    proc::configure_spawn(&mut cmd);
    // On Windows inherit the terminal for Ctrl+C, and put the child and
    // descendants in a job so even a forced stop only affects this Runner.
    #[cfg(windows)]
    let job = proc::JobGuard::new()?;
    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::process(format!("Could not launch SDK Runner: {e}")))?;
    #[cfg(windows)]
    job.assign_handle(
        child
            .raw_handle()
            .ok_or_else(|| AppError::process("Missing Runner handle"))?,
    )?;
    let pid = child
        .id()
        .ok_or_else(|| AppError::process("Missing Runner PID"))?;
    let exe = proc::resolve_process_executable_path(pid).unwrap_or_else(|| python.to_owned());
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::process("Missing Runner stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::process("Missing Runner stderr"))?;

    let secret = target.token.as_deref();
    let logs = async {
        tokio::join!(
            forward(ctx, stdout, "stdout", secret),
            forward(ctx, stderr, "stderr", secret)
        )
    };
    tokio::pin!(logs);
    let mut outcome = None;
    let monitor = observe(ctx, target);
    tokio::pin!(monitor);
    let signal = interrupt();
    tokio::pin!(signal);
    let status = loop {
        tokio::select! {
            result = child.wait() => break result?,
            both = &mut logs, if outcome.is_none() => outcome = Some(both),
            err = &mut monitor => {
                stop(ctx, &mut child, pid, &exe).await?;
                return Err(err);
            }
            _ = &mut signal => {
                stop(ctx, &mut child, pid, &exe).await?;
                if output::is_json(ctx) {
                    output::emit_ok(ctx, "dev_run", json!({"status":"interrupted","exit_code":130}))?;
                } else {
                    note(ctx, "Runner stopped.");
                }
                return Ok(130);
            }
        }
    };
    // A plugin may leave a worker holding the inherited pipes open.
    if outcome.is_none() {
        outcome = tokio::time::timeout(Duration::from_secs(1), logs)
            .await
            .ok();
    }
    if !status.success() {
        let (_, error) = outcome.unwrap_or_default();
        let err = if error.contains("HTTP 401") || error.contains("401 Unauthorized") {
            AppError::network("Core rejected the Runner token (401). Check registration, credentials and whether Core reloaded the slot.").with_payload("reason","unauthorized")
        } else if error.contains("ConnectionRefusedError") || error.contains("Connect call failed")
        {
            AppError::network("Core refused the connection. Check its SDK Bridge listener and port, then rerun 'astr dev plugin run'.").with_payload("reason","connection_refused")
        } else {
            AppError::process(format!(
                "SDK Runner exited ({status}). {error} Check the Core logs and reload the plugin if its declarations changed."
            ))
        };
        return Err(err);
    }
    let stopped = match target.endpoint {
        Endpoint::Listen(_) => "stopped",
        Endpoint::Connect(_) => "disconnected",
    };
    note(ctx, &format!("Runner {stopped}."));
    if output::is_json(ctx) {
        output::emit_ok(
            ctx,
            "dev_run",
            json!({"status":stopped,"instance":target.instance}),
        )?;
    }
    Ok(0)
}

async fn observe(ctx: &CliContext, target: &Target) -> AppError {
    if let Endpoint::Listen(address) = target.endpoint {
        // The SDK does not emit a readiness event. Wait for a TCP accept
        // without upgrading to WebSocket or claiming the one Host session.
        let bound = async {
            while tokio::net::TcpStream::connect(address).await.is_err() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(15), bound)
            .await
            .is_err()
        {
            return AppError::process(format!(
                "Runner did not start listening on {address} within 15s."
            ));
        }
        note(ctx, &format!("Runner listening at ws://{address}"));
        if target.token.is_none() {
            let hint = if target.instance.is_some() {
                "Set a token in Core's Runner registration to require authentication."
            } else {
                "Set ASTRBOT_RUNNER_TOKEN to require authentication."
            };
            note(
                ctx,
                &format!("Local processes can connect without a token. {hint}"),
            );
        }
        if target.instance.is_none() {
            note(
                ctx,
                "In AstrBot, open Install Extension → Remote Plugin and enter the Runner URL. Ctrl+C stops the Runner.",
            );
        }
        if let Err(err) = target.on_listening(ctx).await {
            return err;
        }
    } else {
        note(
            ctx,
            "Connecting to the managed Core listener. Ctrl+C stops this Runner.",
        );
    }
    if target.instance.is_none() {
        return std::future::pending().await;
    }
    note(
        ctx,
        "Core registration pending. Verify in WebChat or check Core's plugin status.",
    );
    let mut previous = String::new();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if let Some(state) = target.status(ctx).await
            && state != previous
        {
            if matches!(state.as_str(), "circuit_open" | "failed") {
                let message =
                    format!("Core reports {state}. Check its logs and reload the plugin.");
                if matches!(target.endpoint, Endpoint::Connect(_)) {
                    return AppError::process(message).with_payload("reason", state);
                }
                // Keep the listener alive for a fresh connection after reload.
                output::emit_warning(ctx, &message);
            } else {
                note(ctx, &format!("Core plugin state: {state}"));
            }
            previous = state;
        }
    }
}

async fn forward(
    ctx: &CliContext,
    pipe: impl AsyncRead + Unpin,
    stream: &str,
    token: Option<&str>,
) -> String {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    let mut last = String::new();
    let mut traceback = false;
    while let Ok(n) = reader.read_until(b'\n', &mut line).await {
        if n == 0 {
            break;
        }
        let raw = String::from_utf8_lossy(&line);
        let message = match token {
            Some(token) if !token.is_empty() => raw.trim_end().replace(token, "[redacted]"),
            _ => raw.trim_end().to_owned(),
        };
        line.clear();
        if !message.is_empty() {
            last = message.chars().take(512).collect();
        }
        // Human mode shows the actionable exception. Keep full diagnostics
        // for verbose sessions and machine-readable log consumers.
        if stream == "stderr"
            && ctx.format == OutputFormat::Human
            && !log::log_enabled!(log::Level::Info)
        {
            if message.starts_with("Traceback (most recent call last):") {
                traceback = true;
                continue;
            }
            if traceback {
                if message.starts_with(' ') || message.is_empty() {
                    continue;
                }
                traceback = false;
            }
        }
        if !ctx.quiet {
            match ctx.format {
                OutputFormat::JsonStream => json_stream::write_value_frame(
                    "log",
                    &json!({"stream":stream,"message":message}),
                ),
                OutputFormat::Human if stream == "stdout" => println!("{message}"),
                _ => eprintln!("{message}"),
            }
        }
    }
    last
}

async fn interrupt() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => (),
            _ = term.recv() => (),
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn stop(_ctx: &CliContext, child: &mut Child, pid: u32, exe: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let options = proc::ShutdownOptions {
            data_root: _ctx.paths.root(),
            helper_exe: None,
        };
        let _ = proc::graceful_shutdown("plugin", pid, exe, &[], &options).await;
    }
    if tokio::time::timeout(Duration::from_secs(3), child.wait())
        .await
        .is_err()
    {
        if proc::force_kill(pid, exe, &[]).await.is_err() {
            child.start_kill()?;
        }
        child.wait().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::super::{DevCommand, PluginCommand};
    use crate::cli::{Cli, Command};

    #[test]
    fn run_exposes_a_port_without_role_selection() -> Result<(), clap::Error> {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(
                ["astr", "dev", "plugin", "run"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        for (args, expected) in [
            (&[][..], None),
            (&["--port", "6201"][..], Some(6201)),
            (&["--instance", "dev"][..], None),
        ] {
            let Command::Dev(DevCommand::Plugin(PluginCommand::Run(run))) = parse(args)?.command
            else {
                panic!("expected plugin run");
            };
            assert_eq!(run.port, expected);
        }
        for flag in ["--ws", "--ws-listen", "--client", "--server"] {
            assert!(parse(&[flag]).is_err());
        }
        for value in ["0", "65536", "-1"] {
            assert!(parse(&["--port", value]).is_err());
        }
        Ok(())
    }
}
