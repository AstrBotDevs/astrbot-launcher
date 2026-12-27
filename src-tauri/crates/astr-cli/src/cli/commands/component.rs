//! `astr component` subcommands: list, install, reinstall, remove.

use clap::Subcommand;

use astr_cli_lib::component::{
    ComponentId, ComponentsSnapshot, build_components_snapshot, install_component,
    reinstall_component, uninstall_component,
};
use astr_cli_lib::error::Result;

use super::super::context::CliContext;
use super::super::output::{emit_ok, emit_result};

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum ComponentCommand {
    /// Show installation status of Python, uv, and Node.js.
    List,
    /// Install a component.
    Install { id: ComponentId },
    /// Reinstall a component from scratch.
    Reinstall { id: ComponentId },
    /// Uninstall a component.
    Remove {
        id: ComponentId,
        #[arg(long)]
        yes: bool,
    },
}

pub async fn component_cmd(ctx: &mut CliContext, cmd: ComponentCommand) -> Result<i32> {
    // `install_component` / `reinstall_component` / `uninstall_component`
    // acquire the per-component cross-process lock internally; locking it again
    // here would deadlock on the second file handle in the same process.
    match cmd {
        ComponentCommand::List => {
            let snapshot = build_components_snapshot(&ctx.paths);
            emit_result(ctx, &snapshot, print_components)?;
        }
        ComponentCommand::Install { id } => {
            let msg = install_component(&ctx.client, &ctx.paths, &ctx.config, id, Some(ctx.sink()))
                .await?;
            ctx.rebuild_client()?;
            emit_ok(
                ctx,
                "component_install",
                serde_json::json!({ "id": id, "message": msg }),
            )?;
        }
        ComponentCommand::Reinstall { id } => {
            let msg =
                reinstall_component(&ctx.client, &ctx.paths, &ctx.config, id, Some(ctx.sink()))
                    .await?;
            ctx.rebuild_client()?;
            emit_ok(
                ctx,
                "component_reinstall",
                serde_json::json!({ "id": id, "message": msg }),
            )?;
        }
        ComponentCommand::Remove { id, yes } => {
            if !yes {
                ctx.require_interactive_confirmation(&format!(
                    "Uninstall component '{}'?",
                    id.display_name()
                ))?;
            }
            let msg = uninstall_component(&ctx.paths, id)?;
            ctx.rebuild_client()?;
            emit_ok(
                ctx,
                "component_remove",
                serde_json::json!({ "id": id, "message": msg }),
            )?;
        }
    }
    Ok(0)
}

fn print_components(snapshot: &ComponentsSnapshot) {
    for c in &snapshot.components {
        println!(
            "{:<16} {:<13} {}",
            c.id,
            if c.installed {
                "installed"
            } else {
                "not installed"
            },
            c.description
        );
    }
}
