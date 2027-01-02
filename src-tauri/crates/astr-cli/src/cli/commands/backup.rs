//! `astr backup` subcommands: create, list, restore, delete.

use clap::Subcommand;

use astr_cli_lib::backup::{BackupInfo, delete_backup, list_backups};
use astr_cli_lib::error::Result;
use astr_cli_lib::ops::{create_backup_flow, restore_backup_flow};
use astr_cli_lib::paths::DEFAULT_INSTANCE_ID;

use super::super::context::CliContext;
use super::super::output::{emit_ok, emit_result, is_json};

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum BackupCommand {
    /// Create a backup of an instance's `data/` directory.
    Create {
        /// Target instance ID (defaults to the built-in `default` instance).
        #[arg(default_value = DEFAULT_INSTANCE_ID)]
        id: String,
    },
    /// List existing backups.
    List,
    /// Restore a backup into its recorded instance (must be stopped).
    Restore {
        /// Backup filename (inside `<data_dir>/backups`) or full path.
        backup: String,
        #[arg(long)]
        yes: bool,
    },
    /// Delete a backup archive.
    Delete {
        backup: String,
        #[arg(long)]
        yes: bool,
    },
}

pub async fn backup_cmd(ctx: &CliContext, cmd: BackupCommand) -> Result<i32> {
    match cmd {
        BackupCommand::Create { id } => {
            let path = create_backup_flow(ctx, &id, false).await?;
            if is_json(ctx) {
                emit_ok(
                    ctx,
                    "backup_create",
                    serde_json::json!({ "instance_id": id, "path": path }),
                )?;
            } else if !ctx.quiet {
                println!("Created backup for instance '{id}'.\nSaved to {path}");
            }
        }
        BackupCommand::List => {
            let backups = list_backups(&ctx.paths)?;
            emit_result(ctx, &backups, |list| print_backups(list))?;
        }
        BackupCommand::Restore { backup, yes } => {
            if !yes {
                ctx.require_interactive_confirmation(&format!(
                    "Restore backup '{backup}'? Existing instance data will be overwritten."
                ))?;
            }
            let outcome = restore_backup_flow(ctx, &backup).await?;
            emit_ok(
                ctx,
                "backup_restore",
                serde_json::json!({
                    "instance_id": outcome.instance_id,
                    "version": outcome.version,
                }),
            )?;
        }
        BackupCommand::Delete { backup, yes } => {
            if !yes {
                ctx.require_interactive_confirmation(&format!("Delete backup '{backup}'?"))?;
            }
            delete_backup(&ctx.paths, &backup)?;
            emit_ok(
                ctx,
                "backup_delete",
                serde_json::json!({ "backup": backup }),
            )?;
        }
    }
    Ok(0)
}

fn print_backups(backups: &[BackupInfo]) {
    if backups.is_empty() {
        println!("No backups found.");
        return;
    }
    for b in backups {
        if b.corrupted {
            println!(
                "{:<48} CORRUPTED ({})",
                b.filename,
                b.parse_error.as_deref().unwrap_or("unknown error")
            );
        } else {
            println!(
                "{:<48} {:<16} {:<12} {}",
                b.filename, b.metadata.instance_id, b.metadata.version, b.metadata.created_at
            );
        }
    }
}
