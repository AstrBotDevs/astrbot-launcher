//! `astr instance` subcommands: the single entry point for instance
//! management (list, info, create, remove, set, start, stop, restart, logs,
//! repair, rebuild).

use clap::{Subcommand, ValueEnum};
use serde::Serialize;

use astr_cli_lib::component;
use astr_cli_lib::config::DEFAULT_INSTANCE_HOST;
use astr_cli_lib::download::remove_version;
use astr_cli_lib::error::{AppError, Result};
use astr_cli_lib::instance::crud::{
    CreateInstanceOptions, UpdateInstanceOptions, is_reserved_instance_id,
};
use astr_cli_lib::instance::types::{
    InstanceState, InstanceStatus, RepairPreserveScope, RuntimeInstanceInfo,
};
use astr_cli_lib::ipc::{DaemonClient, DaemonInfo};
use astr_cli_lib::ops::{
    collect_status, collect_status_snapshot, create_instance, delete_instance_flow,
    rebuild_instance_manifest_flow, repair_instance_flow, restart_instance, start_instance,
    stop_instance, update_instance_flow,
};
use astr_cli_lib::paths::DEFAULT_INSTANCE_ID;
use astr_cli_lib::supervisor::credentials::DefaultCredentialsDetector;
use astr_cli_lib::supervisor::logs::read_logs_from_disk;

use super::super::context::{CliContext, OutputFormat};
use super::super::output::{
    RuntimeEventForwarder, emit_ok, emit_result, emit_warning, format_state, is_json,
    print_log_line,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RepairScopeArg {
    Data,
    Plugins,
    All,
    Database,
}

impl From<RepairScopeArg> for RepairPreserveScope {
    fn from(arg: RepairScopeArg) -> Self {
        match arg {
            RepairScopeArg::Data => Self::DataDirectory,
            RepairScopeArg::Plugins => Self::ConfigAndDataFiles,
            RepairScopeArg::All => Self::CoreConfigAndDataFiles,
            RepairScopeArg::Database => Self::DatabaseOnly,
        }
    }
}

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum InstanceCommand {
    /// Create a new instance (auto-generated ID when omitted; the built-in
    /// `default` id is reserved and always exists already).
    Create {
        /// Instance ID (auto-generated when omitted).
        id: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        version: Option<String>,
        #[arg(long, default_value = DEFAULT_INSTANCE_HOST)]
        host: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Start the instance after creation.
        #[arg(long)]
        start: bool,
    },
    /// List all instances (status + daemon health). Replaces the old
    /// `astr status` / `astr ps`.
    List,
    /// Show detailed information about an instance (replaces the old
    /// `astr info`).
    Info {
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
    },
    /// Start an instance via the background daemon.
    Start {
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
        /// Return immediately instead of waiting for Core readiness.
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop a running instance gracefully (or forcefully with --force).
    Stop {
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
        /// Force kill the process tree immediately.
        #[arg(long)]
        force: bool,
        /// Return immediately without waiting for the process to exit.
        #[arg(long)]
        no_wait: bool,
    },
    /// Restart an instance via the background daemon.
    Restart {
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
        /// Return immediately instead of waiting for Core readiness.
        #[arg(long)]
        no_wait: bool,
    },
    /// Show or follow an instance's logs.
    Logs {
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
        /// Number of trailing lines to show (default 100).
        #[arg(long, short = 'n')]
        tail: Option<usize>,
        /// Follow new log output until Ctrl+C.
        #[arg(long, short = 'f')]
        follow: bool,
    },
    /// Redeploy an instance's Core and virtualenv while preserving data.
    Repair {
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
        /// Which user files to preserve while redeploying Core.
        #[arg(long, value_enum, default_value_t = RepairScopeArg::Data)]
        scope: RepairScopeArg,
    },
    /// Update instance settings (name, host, port, update checks) or version.
    #[command(group(
        clap::ArgGroup::new("changes")
            .required(true)
            .multiple(true)
            .args(["name", "version", "host", "port", "check_update"])
    ))]
    Set {
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        check_update: Option<bool>,
    },
    /// Delete an instance and its local files. The target must be given
    /// explicitly; the built-in `default` instance can never be removed.
    Remove {
        id: String,
        /// Stop the instance first if it is currently running.
        #[arg(long)]
        stop: bool,
        /// Also delete the downloaded version archive if no other instance uses it.
        #[arg(long)]
        prune_versions: bool,
    },
    /// Rebuild the manifest from on-disk instance directories.
    Rebuild,
}

#[derive(Debug, Serialize)]
struct InstanceListEntry {
    id: String,
    name: String,
    version: String,
    state: String,
    pid: Option<u32>,
    host: String,
    port: u16,
    busy: bool,
    pending_auto_backup: bool,
}

#[derive(Debug, Serialize)]
struct InstanceListReport {
    data_dir: String,
    daemon: DaemonInfo,
    instances: Vec<InstanceListEntry>,
}

#[derive(Debug, Serialize)]
struct InstanceInfoView<'a> {
    status: &'a InstanceStatus,
    core_dir: String,
    venv_dir: String,
    logs_dir: String,
    data_dir: String,
}

pub async fn instance_cmd(ctx: &CliContext, cmd: InstanceCommand) -> Result<i32> {
    match cmd {
        InstanceCommand::Create {
            id,
            name,
            version,
            host,
            port,
            start,
        } => {
            ctx.ensure_initialized()?;
            let version = version.unwrap_or_default();
            let display_name = name.unwrap_or_else(|| id.clone().unwrap_or_default());
            let new_id = create_instance(
                ctx,
                CreateInstanceOptions {
                    id,
                    name: display_name,
                    version: version.clone(),
                    host,
                    port,
                },
            )
            .await?;
            let state = if start {
                let mut forwarder = RuntimeEventForwarder::new(ctx);
                let mut on_event = |msg| forwarder.forward(msg);
                let info = start_instance(ctx, &new_id, true, &mut on_event).await?;
                print_default_credentials(ctx, &new_id);
                info
            } else {
                RuntimeInstanceInfo::stopped(&new_id)
            };
            if is_json(ctx) {
                emit_ok(
                    ctx,
                    "instance_create",
                    serde_json::json!({
                        "id": new_id,
                        "version": version,
                        "state": state,
                    }),
                )?;
            } else if !ctx.quiet {
                println!(
                    "Created instance '{}' with AstrBot {} (state: {})",
                    new_id,
                    version,
                    format_state(state.state)
                );
                if state.state == InstanceState::Stopped {
                    println!("Run `astr instance start {new_id}` to launch it.");
                }
            }
        }
        InstanceCommand::List => {
            let (daemon, rows) = collect_status_snapshot(ctx, None).await?;
            let entries: Vec<InstanceListEntry> = rows
                .iter()
                .map(|r| InstanceListEntry {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    version: r.version.clone(),
                    state: if r.busy {
                        "busy".to_string()
                    } else {
                        format_state(r.state).to_string()
                    },
                    pid: r.pid,
                    host: r.configured_host.clone(),
                    port: r.configured_port,
                    busy: r.busy,
                    pending_auto_backup: r.pending_auto_backup,
                })
                .collect();
            let report = InstanceListReport {
                data_dir: ctx.paths.root().display().to_string(),
                daemon,
                instances: entries,
            };
            emit_result(ctx, &report, |r| {
                println!(
                    "Data dir: {} | Daemon: {}",
                    r.data_dir,
                    if r.daemon.health == astr_cli_lib::ipc::protocol::DaemonHealth::Healthy {
                        match r.daemon.pid {
                            Some(pid) => format!("running (pid {pid})"),
                            None => "running".to_string(),
                        }
                    } else {
                        "stopped".to_string()
                    }
                );
                if r.instances.is_empty() {
                    println!("No instances configured.");
                    return;
                }
                println!(
                    "{:<16} {:<16} {:<12} {:<10}",
                    "ID", "NAME", "VERSION", "STATE"
                );
                for e in &r.instances {
                    println!(
                        "{:<16} {:<16} {:<12} {:<10}",
                        e.id,
                        truncate(&e.name, 16),
                        if e.version.is_empty() {
                            "—".to_string()
                        } else {
                            e.version.clone()
                        },
                        e.state,
                    );
                    let mut notes: Vec<String> = Vec::new();
                    if let Some(pid) = e.pid {
                        notes.push(format!("pid {pid}"));
                    }
                    if e.pending_auto_backup {
                        notes
                            .push("interrupted upgrade: auto-backup awaits resolution".to_string());
                    }
                    if !notes.is_empty() {
                        println!("    {}", notes.join(" | "));
                    }
                }
            })?;
        }
        InstanceCommand::Info { id } => {
            let mut rows = collect_status(ctx, Some(&id)).await?;
            let row = rows
                .pop()
                .ok_or_else(|| AppError::instance_not_found(&id))?;
            let core_dir = ctx.paths.instance_core_dir(&id);
            let venv_dir = ctx.paths.instance_venv_dir(&id);
            emit_result(
                ctx,
                &InstanceInfoView {
                    status: &row,
                    core_dir: core_dir.display().to_string(),
                    venv_dir: venv_dir.display().to_string(),
                    logs_dir: ctx.paths.instance_logs_dir(&id).display().to_string(),
                    data_dir: core_dir.join("data").display().to_string(),
                },
                |v| {
                    let s = v.status;
                    println!("ID:              {}", s.id);
                    println!("Name:            {}", s.name);
                    println!(
                        "Version:         {}",
                        if s.version.is_empty() {
                            "— (resolved on first start)".to_string()
                        } else {
                            s.version.clone()
                        }
                    );
                    println!("State:           {}", format_state(s.state));
                    if let Some(pid) = s.pid {
                        println!("PID:             {pid}");
                    }
                    println!(
                        "Host / Port:     {}:{} (actual port {})",
                        s.configured_host, s.configured_port, s.port
                    );
                    println!("Dashboard:       {}", s.dashboard_enabled);
                    println!("Check updates:   {}", s.check_update_enabled);
                    if s.busy {
                        println!("Busy:            yes");
                    }
                    if s.pending_auto_backup {
                        println!("Interrupted:     auto-backup awaits resolution");
                    }
                    println!("Core dir:        {}", v.core_dir);
                    println!("Venv dir:        {}", v.venv_dir);
                    println!("Data dir:        {}", v.data_dir);
                    println!("Logs dir:        {}", v.logs_dir);
                },
            )?;
        }
        InstanceCommand::Start { id, no_wait } => {
            let mut forwarder = RuntimeEventForwarder::new(ctx);
            let mut on_event = |msg| forwarder.forward(msg);
            let info = start_instance(ctx, &id, !no_wait, &mut on_event).await?;
            if !no_wait {
                print_default_credentials(ctx, &id);
            }
            emit_result(ctx, &info, |i| print_runtime("Started", i))?;
        }
        InstanceCommand::Stop { id, force, no_wait } => {
            let info = stop_instance(ctx, &id, force, !no_wait).await?;
            emit_result(ctx, &info, |i| {
                if i.state == InstanceState::Stopped {
                    println!("Instance '{id}' is stopped.");
                } else {
                    print_runtime("Stop requested for", i);
                }
            })?;
        }
        InstanceCommand::Restart { id, no_wait } => {
            let mut forwarder = RuntimeEventForwarder::new(ctx);
            let mut on_event = |msg| forwarder.forward(msg);
            let info = restart_instance(ctx, &id, !no_wait, &mut on_event).await?;
            if !no_wait {
                print_default_credentials(ctx, &id);
            }
            emit_result(ctx, &info, |i| print_runtime("Restarted", i))?;
        }
        InstanceCommand::Logs { id, tail, follow } => {
            logs(ctx, &id, tail, follow).await?;
        }
        InstanceCommand::Repair { id, scope } => {
            repair(ctx, &id, scope).await?;
        }
        InstanceCommand::Set {
            id,
            name,
            version,
            host,
            port,
            check_update,
        } => {
            let mut forwarder = RuntimeEventForwarder::new(ctx);
            let mut on_event = |msg| forwarder.forward(msg);
            let result = update_instance_flow(
                ctx,
                &id,
                UpdateInstanceOptions {
                    name,
                    version,
                    host,
                    port,
                    check_update_enabled: check_update,
                },
                &mut on_event,
            )
            .await?;
            emit_result(ctx, &result, |r| {
                if r.from_version == r.to_version {
                    println!("Updated settings for instance '{}'.", r.instance_id);
                    if r.applies_on_next_start {
                        println!("Note: address/port changes take effect on the next start.");
                    }
                } else {
                    println!(
                        "Updated instance '{}' from {} to {} (restarted: {})",
                        r.instance_id, r.from_version, r.to_version, r.restarted
                    );
                }
            })?;
        }
        InstanceCommand::Remove {
            id,
            stop,
            prune_versions,
        } => {
            // Reject the built-in instance before ANY side effect (including
            // the --stop daemon stop below).
            if is_reserved_instance_id(&id) {
                return Err(AppError::other(format!(
                    "The built-in instance '{DEFAULT_INSTANCE_ID}' cannot be removed"
                )));
            }
            let version = ctx
                .manifest()?
                .instances
                .get(&id)
                .map(|i| i.version.clone())
                .ok_or_else(|| AppError::instance_not_found(&id))?;
            ctx.require_interactive_confirmation(&format!(
                "Delete instance '{id}' (version {version}) and all of its data?"
            ))?;
            if stop
                && astr_cli_lib::ops::active_instance_ids(&ctx.paths)
                    .await?
                    .contains(&id)
            {
                stop_instance(ctx, &id, false, true).await?;
            }
            let warnings = delete_instance_flow(ctx, &id).await?;
            for w in &warnings {
                emit_warning(ctx, &w.message);
            }
            let mut removed_version = None;
            let mut pruned = Vec::new();
            if prune_versions {
                let still_used = ctx
                    .manifest()?
                    .instances
                    .values()
                    .any(|i| i.version == version);
                if !still_used {
                    pruned = remove_version(&ctx.paths, &version)?
                        .into_iter()
                        .map(|w| w.message)
                        .collect();
                    removed_version = Some(version);
                }
            }
            if is_json(ctx) {
                emit_ok(
                    ctx,
                    "instance_remove",
                    serde_json::json!({
                        "id": id,
                        "removed_version": removed_version,
                        "warnings": warnings.iter().map(|w| &w.message).collect::<Vec<_>>(),
                        "prune_warnings": pruned,
                    }),
                )?;
            } else {
                if !ctx.quiet {
                    println!("Deleted instance '{id}'.");
                }
                for w in &pruned {
                    emit_warning(ctx, w);
                }
            }
        }
        InstanceCommand::Rebuild => {
            let result = rebuild_instance_manifest_flow(ctx).await?;
            emit_result(ctx, &result, |r| {
                println!(
                    "Rebuilt manifest: {} instances, {} installed versions.",
                    r.instances, r.versions
                );
            })?;
        }
    }
    Ok(0)
}

async fn logs(ctx: &CliContext, id: &str, tail: Option<usize>, follow: bool) -> Result<i32> {
    astr_cli_lib::config::validate_instance_id(id)?;
    let count = tail.unwrap_or(100);

    if let Some(mut client) = DaemonClient::connect_existing(&ctx.paths).await? {
        if follow {
            let mut on_line =
                |line: astr_cli_lib::ipc::protocol::LogLine| print_log_line(ctx, &line);
            let stream = client.stream_logs(id, tail, true, &mut on_line);
            tokio::select! {
                res = stream => res?,
                _ = tokio::signal::ctrl_c() => {},
            }
            emit_log_stream_end(ctx, id, true)?;
            return Ok(0);
        }
        client
            .stream_logs(id, Some(count), false, &mut |line| {
                print_log_line(ctx, &line);
            })
            .await?;
        emit_log_stream_end(ctx, id, false)?;
        return Ok(0);
    }

    if follow {
        return Err(AppError::daemon_unavailable(
            "Cannot follow logs while the daemon is not running. Start the instance first.",
        ));
    }

    let lines = read_logs_from_disk(&ctx.paths.instance_logs_dir(id), count)?;
    for line in &lines {
        print_log_line(ctx, line);
    }
    if lines.is_empty() && !is_json(ctx) && !ctx.quiet {
        eprintln!("No logs found for instance '{id}'.");
    }
    emit_log_stream_end(ctx, id, false)?;
    Ok(0)
}

fn emit_log_stream_end(ctx: &CliContext, id: &str, follow: bool) -> Result<()> {
    if ctx.format == OutputFormat::JsonStream {
        emit_result(
            ctx,
            &serde_json::json!({ "ok": true, "instance_id": id, "follow": follow }),
            |_| {},
        )?;
    }
    Ok(())
}

async fn repair(ctx: &CliContext, instance_id: &str, scope: RepairScopeArg) -> Result<i32> {
    ctx.require_interactive_confirmation(&format!(
        "Repair instance '{instance_id}'? Core and virtualenv will be redeployed (scope: {scope:?})."
    ))?;
    let version = ctx
        .manifest()?
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?
        .version
        .clone();
    component::ensure_components_for_version(
        &ctx.client,
        &ctx.paths,
        &ctx.config,
        &version,
        Some(ctx.sink()),
    )
    .await?;
    repair_instance_flow(ctx, instance_id, scope.into()).await?;
    emit_ok(
        ctx,
        "repair",
        serde_json::json!({ "instance_id": instance_id }),
    )?;
    Ok(0)
}

fn print_runtime(verb: &str, info: &RuntimeInstanceInfo) {
    println!(
        "{verb} instance '{}': state={}{}",
        info.instance_id,
        format_state(info.state),
        match info.pid {
            Some(pid) => format!(" (pid {pid}, port {})", info.port),
            None => String::new(),
        }
    );
}

/// Surface the instance's initial default credentials when a freshly started
/// instance printed them (first run only). Detection mirrors the desktop
/// shell's log follower: scan recently persisted stdout lines with the shared
/// detector, and only announce a complete username + password pair. Skipped in
/// `--json`/`--json-stream` modes (machine consumers read logs themselves)
/// and after `--no-wait` (the lines are not persisted yet).
fn print_default_credentials(ctx: &CliContext, id: &str) {
    if is_json(ctx) || ctx.quiet {
        return;
    }
    let Ok(lines) = read_logs_from_disk(&ctx.paths.instance_logs_dir(id), 500) else {
        return;
    };
    let mut detector = DefaultCredentialsDetector::default();
    for line in lines.iter().filter(|l| l.stream == "stdout") {
        if let Some(creds) = detector.push_line(&line.message) {
            eprintln!();
            eprintln!("Default WebUI credentials (initial):");
            eprintln!("  username: {}", creds.username);
            eprintln!("  password: {}", creds.password);
            return;
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
