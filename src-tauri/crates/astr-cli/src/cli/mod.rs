//! Command-line interface definition, presentation, and dispatch.
//!
//! This module tree is compiled only into the `astr` binary; all reusable
//! domain logic lives in the `astr_cli_lib` library.

pub mod commands;
pub mod context;
pub mod error;
pub mod json_stream;
pub mod output;
pub mod progress;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use astr_cli_lib::error::Result;
use astr_cli_lib::proc::run_ctrlc_helper;

use self::commands::backup::{BackupCommand, backup_cmd};
use self::commands::component::{ComponentCommand, component_cmd};
use self::commands::config::{ConfigCommand, config_cmd};
use self::commands::daemon::{DaemonCommand, daemon_cmd};
use self::commands::dev::{DevCommand, PluginCommand, dev_cmd};
use self::commands::instance::{InstanceCommand, instance_cmd};
use self::commands::runtime::RunArgs;
use self::commands::update::{UpdateArgs, update_cmd};
use self::commands::version::{VersionCommand, version_cmd};
use self::context::{CliContext, OutputFormat};

pub const HELP_LINKS: &str = "Documentation: https://docs.astrbot.app/en/use/astr-cli.html\n\
                              GitHub: https://github.com/AstrBotDevs/AstrBot";

#[derive(Debug, Parser)]
#[command(
    name = "astr",
    version,
    disable_help_subcommand = true,
    about = "Deploy, update, and manage AstrBot instances from the command line",
    long_about = "astr manages AstrBot runtimes, versions, and instances. The built-in `default` \
                  instance always exists — after install, plain users only need `astr run`. \
                  Background management lives under `astr instance` (start/stop/restart/logs/...), \
                  supervised by a lightweight daemon that only manages its own processes. \
                  `astr run` executes Core in the foreground without a daemon and registers \
                  nothing globally.",
    after_help = HELP_LINKS
)]
pub struct Cli {
    /// Data directory (config, versions, instances, backups, logs).
    #[arg(long, global = true, env = "ASTR_DATA_DIR")]
    pub data_dir: Option<PathBuf>,

    /// Emit machine-readable JSON on stdout (progress is suppressed; diagnostics go to stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// Stream NDJSON events (`progress`, `log`, `diagnostic`, `result`/`error`) on stdout.
    #[arg(long, global = true, conflicts_with_all = ["json", "quiet"])]
    pub json_stream: bool,

    /// Assume "yes" for all confirmation prompts (required for non-interactive destructive commands).
    #[arg(long, short = 'y', global = true)]
    pub yes: bool,

    /// Suppress non-essential human output.
    #[arg(long, short = 'q', global = true)]
    pub quiet: bool,

    /// Increase log verbosity (-v: info, -vv: debug, -vvv: trace).
    #[arg(long, short = 'v', global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum Command {
    /// Run Core in the foreground without the daemon (for systemd / Docker / scripts).
    Run(RunArgs),

    /// Manage instances: list, info, create, remove, set, start, stop,
    /// restart, logs, repair, rebuild. The built-in `default` instance always
    /// exists and can never be created or removed.
    #[command(subcommand)]
    Instance(InstanceCommand),
    /// Download and manage AstrBot release archives.
    #[command(subcommand)]
    Version(VersionCommand),
    /// Check for and install updates to the astr CLI binary itself.
    #[cfg_attr(not(feature = "self-update"), command(hide = true))]
    SelfUpdate(UpdateArgs),
    /// Install and inspect managed Python, uv, and Node.js runtimes.
    #[command(subcommand)]
    Component(ComponentCommand),
    /// Inspect and modify CLI configuration.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Create, list, restore, and delete instance backups.
    #[command(subcommand)]
    Backup(BackupCommand),
    /// Inspect or control the background daemon.
    #[command(subcommand)]
    Daemon(DaemonCommand),

    /// Develop AstrBot SDK plugins.
    #[command(subcommand)]
    Dev(DevCommand),

    /// Internal Windows console CTRL+C helper (not for direct use).
    /// Takes an instance ID and resolves the target PID from the daemon.
    #[command(name = "__ctrlc", hide = true)]
    CtrlcHelper { instance_id: String },
}

/// Entry point used by `src/main.rs`: runs the CLI and returns the process exit code.
pub async fn run(cli: Cli) -> i32 {
    if (cli.json || cli.json_stream)
        && matches!(
            cli.command,
            Command::Dev(DevCommand::Plugin(PluginCommand::Lsp { .. }))
        )
    {
        eprintln!("error: LSP owns stdout. Remove --json and --json-stream.");
        return 2;
    }
    let format = cli.output_format();
    match dispatch(cli).await {
        Ok(code) => code,
        Err(err) => {
            error::render_error(format, &err);
            err.exit_code()
        }
    }
}

pub async fn dispatch(cli: Cli) -> Result<i32> {
    if let Command::CtrlcHelper { instance_id } = cli.command {
        run_ctrlc_helper(&instance_id, cli.data_dir.as_deref()).await?;
        return Ok(0);
    }

    let format = cli.output_format();
    let from_autostart = matches!(
        cli.command,
        Command::Daemon(DaemonCommand::Serve {
            from_autostart: true
        })
    );
    if !from_autostart {
        init_logging(cli.verbose, format);
    }

    let paths = astr_cli_lib::paths::Paths::resolve(cli.data_dir.as_deref())?;
    // An editor may start the language server automatically. Only commands
    // needing application state should import data or create an instance.
    let context = || {
        if let Err(err) = astr_cli_lib::migration::import_launcher_data(&paths) {
            log::warn!("Legacy import check failed (ignored): {err}");
        }
        CliContext::new(cli.data_dir.as_deref(), format, cli.yes, cli.quiet)
    };

    match cli.command {
        Command::Run(args) => commands::runtime::run(&context()?, args).await,
        Command::Instance(cmd) => instance_cmd(&context()?, cmd).await,
        Command::Version(cmd) => version_cmd(&context()?, cmd).await,
        Command::SelfUpdate(args) => update_cmd(&context()?, args).await,
        Command::Component(cmd) => component_cmd(&mut context()?, cmd).await,
        Command::Config(cmd) => config_cmd(&mut context()?, cmd),
        Command::Backup(cmd) => backup_cmd(&context()?, cmd).await,
        Command::Dev(cmd) => dev_cmd(&paths, context, cmd).await,
        Command::Daemon(cmd) => daemon_cmd(&context()?, cmd).await,
        Command::CtrlcHelper { .. } => Ok(0),
    }
}

impl Cli {
    fn output_format(&self) -> OutputFormat {
        if self.json_stream {
            OutputFormat::JsonStream
        } else if self.json {
            OutputFormat::Json
        } else {
            OutputFormat::Human
        }
    }
}

fn init_logging(verbosity: u8, format: OutputFormat) {
    let default_level = match verbosity {
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    };
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(default_level));
    match format {
        OutputFormat::JsonStream => {
            // Route `log` records into the same stdout NDJSON stream as structured
            // diagnostic frames (`env_logger` holds the stdout lock per record).
            builder.target(env_logger::Target::Stdout);
            builder.format(|buf, record| {
                let level = record.level().to_string().to_ascii_lowercase();
                json_stream::write_frame_to(
                    buf,
                    "diagnostic",
                    &serde_json::json!({
                        "level": level,
                        "target": record.target(),
                        "message": record.args().to_string(),
                    }),
                )
            });
        }
        OutputFormat::Json | OutputFormat::Human => {
            // Logs always go to stderr so stdout stays pure for data / JSON output.
            builder.target(env_logger::Target::Stderr);
            if format == OutputFormat::Json || verbosity == 0 {
                builder.format_timestamp(None);
            }
        }
    }
    let _ = builder.try_init();
}
