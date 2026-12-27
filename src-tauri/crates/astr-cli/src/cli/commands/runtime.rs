//! Foreground execution: `astr run`.

use clap::Args;

use astr_cli_lib::error::Result;
use astr_cli_lib::paths::DEFAULT_INSTANCE_ID;
use astr_cli_lib::runtime::foreground::run_foreground;

use super::super::context::{CliContext, OutputFormat};
use super::super::json_stream;
use super::super::output::emit_result;

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Target instance ID (defaults to the built-in `default` instance).
    #[arg(default_value = DEFAULT_INSTANCE_ID)]
    pub id: String,
    /// Skip dependency/deployment preflight and launch Core directly.
    #[arg(long)]
    pub skip_preflight: bool,
}

pub async fn run(ctx: &CliContext, args: RunArgs) -> Result<i32> {
    let code = run_foreground(ctx, &args.id, args.skip_preflight).await?;
    if ctx.format == OutputFormat::JsonStream {
        if code == 0 {
            emit_result(
                ctx,
                &serde_json::json!({ "ok": true, "instance_id": args.id, "exit_code": code }),
                |_| {},
            )?;
        } else {
            let err = astr_cli_lib::error::AppError::process(format!(
                "Foreground instance '{}' exited with code {code}",
                args.id
            ));
            json_stream::emit_error(&err);
        }
    }
    Ok(code)
}
