//! `astr version` subcommands: list, installed, install, remove.

use std::time::Duration;

use clap::Subcommand;
use serde::Serialize;

use astr_cli_lib::download::{ensure_version_archive, remove_version, version_users};
use astr_cli_lib::error::{AppError, Result};
use astr_cli_lib::github::fetch_releases;
use astr_cli_lib::instance::types::InstanceState;
use astr_cli_lib::ipc::DaemonClient;
use astr_cli_lib::locking::FileLock;
use astr_cli_lib::ops::delete_instance_flow;

use super::super::context::CliContext;
use super::super::output::{emit_ok, emit_result};

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum VersionCommand {
    /// List releases available on GitHub (cached for 8 hours).
    List {
        /// Bypass the local cache and fetch fresh metadata.
        #[arg(long)]
        refresh: bool,
        /// Include pre-releases in the listing.
        #[arg(long)]
        prerelease: bool,
    },
    /// List AstrBot versions downloaded locally.
    Installed,
    /// Download a specific AstrBot version.
    Install { version: String },
    /// Delete a downloaded AstrBot version archive.
    Remove {
        version: String,
        /// Also delete instances currently using this version.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Serialize)]
struct VersionListEntry {
    tag: String,
    name: String,
    published_at: String,
    prerelease: bool,
    installed: bool,
}

pub async fn version_cmd(ctx: &CliContext, cmd: VersionCommand) -> Result<i32> {
    match cmd {
        VersionCommand::List {
            refresh,
            prerelease,
        } => {
            let mut releases =
                fetch_releases(&ctx.client, &ctx.paths, &ctx.config, refresh).await?;
            if !prerelease {
                releases.retain(|r| !r.prerelease);
            }
            let installed = ctx.manifest()?.installed_versions.clone();
            let view: Vec<VersionListEntry> = releases
                .iter()
                .map(|r| VersionListEntry {
                    tag: r.tag_name.clone(),
                    name: r.name.clone(),
                    published_at: r.published_at.clone(),
                    prerelease: r.prerelease,
                    installed: installed.iter().any(|v| v.version == r.tag_name),
                })
                .collect();
            emit_result(ctx, &view, |list| {
                for r in list {
                    println!(
                        "{:<14} {:<12} {}{}",
                        r.tag,
                        if r.published_at.len() >= 10 {
                            &r.published_at[..10]
                        } else {
                            &r.published_at
                        },
                        r.name,
                        if r.installed { " [installed]" } else { "" }
                    );
                }
            })?;
        }
        VersionCommand::Installed => {
            let installed = ctx.manifest()?.installed_versions.clone();
            emit_result(ctx, &installed, |list| {
                if list.is_empty() {
                    println!(
                        "No versions downloaded. Run `astr instance create` or `astr version install <tag>`."
                    );
                }
                for v in list {
                    println!("{:<14} {}", v.version, v.zip_path);
                }
            })?;
        }
        VersionCommand::Install { version } => {
            // `ensure_version_archive` acquires the per-version cross-process lock
            // internally and reuses the local archive when its SHA-256 matches.
            ensure_version_archive(
                &ctx.client,
                &ctx.paths,
                &ctx.config,
                &version,
                Some(ctx.sink()),
            )
            .await?;
            emit_ok(
                ctx,
                "version_install",
                serde_json::json!({ "version": version }),
            )?;
        }
        VersionCommand::Remove { version, force } => {
            let _lock = FileLock::acquire(
                &ctx.paths,
                &format!("version-{version}"),
                Duration::from_secs(30),
            )?;
            let users = version_users(&ctx.paths, &version)?;
            if !users.is_empty() && !force {
                return Err(AppError::other(format!(
                    "Version '{version}' is used by instances: {}. Stop/remove them first or pass --force.",
                    users.join(", ")
                )));
            }
            // The built-in `default` instance can never be removed — refuse
            // upfront, before any stop/delete side effect of --force.
            if users
                .iter()
                .any(|id| astr_cli_lib::instance::crud::is_reserved_instance_id(id))
            {
                return Err(AppError::other(format!(
                    "Version '{version}' is used by the built-in '{}' instance, which cannot be removed. Point '{}' at another version with `astr instance set {} --version <v>` first.",
                    astr_cli_lib::paths::DEFAULT_INSTANCE_ID,
                    astr_cli_lib::paths::DEFAULT_INSTANCE_ID,
                    astr_cli_lib::paths::DEFAULT_INSTANCE_ID,
                )));
            }
            if force {
                ctx.require_interactive_confirmation(&format!(
                    "Remove version '{version}' used by {} instance(s)?",
                    users.len()
                ))?;
                for id in &users {
                    let mut client = DaemonClient::connect_existing(&ctx.paths).await?;
                    if let Some(c) = client.as_mut()
                        && c.status(Some(id))
                            .await?
                            .first()
                            .is_some_and(|s| s.state != InstanceState::Stopped)
                    {
                        c.stop(id, false, true).await?;
                    }
                    delete_instance_flow(ctx, id).await?;
                }
            }
            let warnings = remove_version(&ctx.paths, &version)?;
            emit_ok(
                ctx,
                "version_remove",
                serde_json::json!({
                    "version": version,
                    "warnings": warnings.iter().map(|w| &w.message).collect::<Vec<_>>(),
                }),
            )?;
        }
    }
    Ok(0)
}
