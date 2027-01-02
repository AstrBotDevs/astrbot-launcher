//! `astr self-update`: check for and install updates to the `astr` CLI binary itself.

use clap::Args;

use astr_cli_lib::error::Result;
#[cfg(feature = "self-update")]
use astr_cli_lib::self_update::{
    SelfUpdateOptions, SelfUpdateResult, apply_self_update, manifest_url_for_version,
    plan_self_update,
};

use super::super::context::CliContext;
#[cfg(feature = "self-update")]
use super::super::output::emit_result;

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Only check for a newer astr CLI release; do not download or install.
    #[arg(long)]
    pub check: bool,
    /// Install a specific astr CLI release version (for example 0.3.17 or v0.3.17).
    #[arg(long, value_name = "VERSION")]
    pub version: Option<String>,
}

#[cfg(not(feature = "self-update"))]
pub async fn update_cmd(_ctx: &CliContext, _args: UpdateArgs) -> Result<i32> {
    Err(astr_cli_lib::error::AppError::other(
        "This build cannot self-update. Update AstrBot Launcher for the bundled copy, or install the standalone astr CLI.",
    ))
}

#[cfg(feature = "self-update")]
pub async fn update_cmd(ctx: &CliContext, args: UpdateArgs) -> Result<i32> {
    let manifest_url = match std::env::var("ASTR_UPDATE_MANIFEST_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => args.version.as_deref().map(manifest_url_for_version),
    };

    let mut options =
        SelfUpdateOptions::new(env!("CARGO_PKG_VERSION"), ctx.launcher.exe().to_path_buf());
    if let Ok(pubkey) = std::env::var("ASTR_UPDATE_PUBKEY")
        && !pubkey.trim().is_empty()
    {
        options.pubkey_base64 = pubkey;
    }
    options.manifest_url = manifest_url;
    options.requested_version = args.version;

    let plan = plan_self_update(&ctx.app.client, &ctx.app.config, &options).await?;
    if args.check || !plan.update_available {
        let result = SelfUpdateResult {
            previous_version: plan.current_version.clone(),
            latest_version: plan.latest_version.clone(),
            current_version: plan.current_version.clone(),
            update_available: plan.update_available,
            updated: false,
            binary_path: plan.target_exe.clone(),
            daemon_was_running: false,
            daemon_restarted: false,
        };
        emit_result(ctx, &result, render_result)?;
        return Ok(0);
    }

    let prompt = format!(
        "Install astr {} (current {}) to {}? Running daemons and instances will be left untouched.",
        plan.latest_version,
        plan.current_version,
        plan.target_exe.display()
    );
    ctx.require_interactive_confirmation(&prompt)?;

    let result = apply_self_update(
        &ctx.app.client,
        &ctx.app.config,
        &ctx.paths,
        ctx.app.sink(),
        &options,
        &plan,
    )
    .await?;
    emit_result(ctx, &result, render_result)?;
    Ok(0)
}

#[cfg(feature = "self-update")]
fn render_result(result: &SelfUpdateResult) {
    if result.updated {
        println!(
            "Updated astr {} -> {} ({})",
            result.previous_version,
            result.current_version,
            result.binary_path.display()
        );
        if result.daemon_was_running {
            println!("The running daemon was left unchanged.");
        }
    } else if result.update_available {
        println!(
            "A new version of astr is available: {} (current: {}). Run `astr self-update` to install.",
            result.latest_version, result.previous_version
        );
    } else {
        println!("astr is already up to date ({}).", result.current_version);
    }
}
