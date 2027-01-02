//! Developer commands for standalone AstrBot SDK plugins.

mod init;
mod run;
mod target;

use std::path::PathBuf;

use astr_cli_lib::dev::{Package, inspect, language_server, project_root};
use astr_cli_lib::error::Result;
use astr_cli_lib::paths::Paths;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::cli::context::{CliContext, OutputFormat};
use crate::cli::{json_stream, output};

const CHECK_FAILED: i32 = 20;

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum DevCommand {
    /// Create, run, check and package a Python SDK plugin.
    #[command(subcommand)]
    Plugin(PluginCommand),
}

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum PluginCommand {
    /// Generate a project from an offline starter template.
    Init(init::InitArgs),
    /// Serve SDK diagnostics and editor features over stdio (experimental).
    Lsp {
        /// Plugin root (default: nearest ancestor with metadata.yaml).
        #[arg(long)]
        project: Option<PathBuf>,
        /// Use stdin/stdout for LSP messages (the default and only transport).
        #[arg(long)]
        stdio: bool,
    },
    /// Start a local WebSocket Runner for a trusted plugin.
    Run(run::RunArgs),
    /// Statically validate a plugin without importing its code.
    Check(CheckArgs),
    /// Check the project and create an installable ZIP.
    Pack(PackArgs),
}

#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Plugin root (default: nearest ancestor with metadata.yaml).
    #[arg(long)]
    project: Option<PathBuf>,
    /// Fail on warnings too.
    #[arg(long)]
    strict: bool,
}

#[derive(Debug, Args)]
pub struct PackArgs {
    #[command(flatten)]
    check: CheckArgs,
    /// Show included and excluded files without writing the archive.
    #[arg(long)]
    dry_run: bool,
    /// Destination directory, relative to the plugin root unless absolute.
    #[arg(long, default_value = "dist")]
    out_dir: PathBuf,
    /// Atomically replace an existing package after verification.
    #[arg(long)]
    force: bool,
}

pub async fn dev_cmd(
    paths: &Paths,
    context: impl FnOnce() -> Result<CliContext>,
    DevCommand::Plugin(cmd): DevCommand,
) -> Result<i32> {
    match cmd {
        PluginCommand::Lsp { project, .. } => {
            let root = project_root(project.as_deref())?;
            language_server(paths, &root).await
        }
        PluginCommand::Init(args) => init::init(&context()?, args),
        PluginCommand::Run(args) => run::run(&context()?, args).await,
        PluginCommand::Check(args) => check(&context()?, args, None).await,
        PluginCommand::Pack(args) => {
            let packaging = Package {
                out_dir: &args.out_dir,
                dry_run: args.dry_run,
                force: args.force,
            };
            check(&context()?, args.check, Some(packaging)).await
        }
    }
}

async fn check(ctx: &CliContext, args: CheckArgs, package: Option<Package<'_>>) -> Result<i32> {
    let root = project_root(args.project.as_deref())?;
    let action = if package.is_some() {
        "dev_pack"
    } else {
        "dev_check"
    };
    let report = inspect(ctx, &root, args.strict, package).await?;
    finish(ctx, action, report)
}

fn diagnostic(d: &Value) -> String {
    let mut at = d["path"].as_str().unwrap_or_default().to_owned();
    if let Some(n) = d["line"].as_u64() {
        at.push_str(&format!(":{n}"));
    }
    format!(
        "{}  {}  {at}\n  {}\n  {}",
        d["severity"].as_str().unwrap_or_default().to_uppercase(),
        d["code"].as_str().unwrap_or_default(),
        d["message"].as_str().unwrap_or_default(),
        d["hint"].as_str().unwrap_or_default()
    )
}

fn finish(ctx: &CliContext, action: &str, mut report: Value) -> Result<i32> {
    let ok = report["ok"] == true;
    let code = if ok { 0 } else { CHECK_FAILED };
    if let Some(obj) = report.as_object_mut() {
        // Installation inputs (including private package URLs) are internal.
        obj.remove("dependencies");
        obj.remove("has_sdk");
        obj.remove("custom_sdk");
    }
    if ctx.format == OutputFormat::JsonStream {
        for d in report["diagnostics"].as_array().into_iter().flatten() {
            json_stream::write_value_frame("diagnostic", d);
        }
    }
    if output::is_json(ctx) {
        if ok {
            output::emit_ok(ctx, action, report)?;
        } else {
            let error = json!({"kind":"plugin_check","code":code,"message":"Plugin validation failed",
                               "action":action,"data":report});
            if ctx.format == OutputFormat::JsonStream {
                json_stream::write_value_frame("error", &error);
            } else {
                output::print_json(&json!({"ok":false,"error":error}))?;
            }
        }
        return Ok(code);
    }

    for d in report["diagnostics"].as_array().into_iter().flatten() {
        eprintln!("{}", diagnostic(d));
    }
    if !ctx.quiet || !ok {
        if let Some(checks) = report["checks"].as_object() {
            for (label, key) in [
                ("Metadata", "metadata"),
                ("Configuration schema", "config"),
                ("Dependencies", "dependency"),
                ("Entrypoint and registrations", "entrypoint"),
                ("Views", "view"),
                ("Skills", "skill"),
            ] {
                let status = match checks[key].as_str() {
                    Some("passed") => "✓",
                    Some("failed") => "✗",
                    Some("warning") => "!",
                    Some("unverified") => "?",
                    _ => "–",
                };
                println!("{status}  {label}");
            }
        }
        let counts = report["counts"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, n)| n.as_u64().is_some_and(|v| v > 0))
            .map(|(key, n)| format!("{key}={n}"))
            .collect::<Vec<_>>();
        if !counts.is_empty() {
            println!("Static declarations: {}", counts.join(", "));
        }
        println!(
            "{}  {} error(s), {} warning(s){}",
            if ok { "PASS" } else { "FAIL" },
            report["errors"],
            report["warnings"],
            if report["strict"] == true {
                " (strict)"
            } else {
                ""
            }
        );
    }
    if let Some(pkg) = report.get("package") {
        let path = pkg["path"].as_str().unwrap_or_default();
        if pkg["dry_run"] == true {
            for item in pkg["included"].as_array().into_iter().flatten() {
                println!(
                    "  + {} ({} bytes)",
                    item["path"].as_str().unwrap_or_default(),
                    item["bytes"]
                );
            }
            for item in pkg["excluded"].as_array().into_iter().flatten() {
                println!(
                    "  - {} ({})",
                    item["path"].as_str().unwrap_or_default(),
                    item["reason"].as_str().unwrap_or_default()
                );
            }
            println!(
                "Would write {path} ({} files, {} bytes before compression)",
                pkg["entries"], pkg["source_bytes"]
            );
        } else if ctx.quiet {
            println!("{path}");
        } else {
            println!(
                "Wrote {path} ({} files, {} bytes)\nSHA-256  {}",
                pkg["entries"],
                pkg["bytes"],
                pkg["sha256"].as_str().unwrap_or_default()
            );
        }
    }
    Ok(code)
}
