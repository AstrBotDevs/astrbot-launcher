//! `astr config` subcommands: show, get, set, path.

use clap::Subcommand;

use astr_cli_lib::config::AppConfig;
use astr_cli_lib::error::{AppError, Result};

use super::super::context::CliContext;
use super::super::output::{emit_ok, emit_result, is_json};

#[derive(Debug, Subcommand)]
#[command(disable_help_subcommand = true)]
pub enum ConfigCommand {
    /// Print the full effective configuration.
    Show,
    /// Print one configuration value.
    Get { key: String },
    /// Set a configuration value and persist it to config.toml.
    Set { key: String, value: String },
    /// Print the path to the config.toml file.
    Path,
}

pub fn config_cmd(ctx: &mut CliContext, cmd: ConfigCommand) -> Result<i32> {
    match cmd {
        ConfigCommand::Show => {
            emit_result(ctx, &ctx.config, |cfg| match toml::to_string_pretty(cfg) {
                Ok(s) => print!("{s}"),
                Err(e) => eprintln!("Failed to format config: {e}"),
            })?;
        }
        ConfigCommand::Get { key } => {
            let value = get_config_value(&ctx.config, &key)?;
            if is_json(ctx) {
                emit_ok(
                    ctx,
                    "config_get",
                    serde_json::json!({ "key": key, "value": value }),
                )?;
            } else {
                println!("{value}");
            }
        }
        ConfigCommand::Set { key, value } => {
            let paths = ctx.paths.clone();
            let key_for_update = key.clone();
            let updated = AppConfig::update(&paths, move |cfg| {
                set_config_value(cfg, &key_for_update, &value)?;
                Ok(cfg.clone())
            })?;
            ctx.config = updated;
            ctx.rebuild_client()?;
            emit_ok(ctx, "config_set", serde_json::json!({ "key": key }))?;
        }
        ConfigCommand::Path => {
            let path = ctx.paths.config_file().display().to_string();
            emit_ok(ctx, "config_path", serde_json::json!({ "path": path }))?;
        }
    }
    Ok(0)
}

fn get_config_value(cfg: &AppConfig, key: &str) -> Result<String> {
    Ok(match key {
        "mainland_acceleration" => cfg.mainland_acceleration.to_string(),
        "github_proxy" => cfg.github_proxy.clone(),
        "proxy_url" => cfg.proxy_url.clone(),
        "proxy_port" => cfg.proxy_port.clone(),
        "proxy_username" => cfg.proxy_username.clone(),
        "proxy_password" => {
            if cfg.proxy_password.is_empty() {
                String::new()
            } else {
                "***".to_string()
            }
        }
        "pypi_mirror" => cfg.pypi_mirror.clone(),
        "nodejs_mirror" => cfg.nodejs_mirror.clone(),
        "npm_registry" => cfg.npm_registry.clone(),
        "check_instance_update" => cfg.check_instance_update.to_string(),
        "ignore_external_path" => cfg.ignore_external_path.to_string(),
        "use_short_instance_id" => cfg.use_short_instance_id.to_string(),
        "lock_check_extension_whitelist" => cfg.lock_check_extension_whitelist.to_string(),
        "startup_timeout_secs" => cfg.startup_timeout_secs.to_string(),
        "shutdown_timeout_secs" => cfg.shutdown_timeout_secs.to_string(),
        "log_max_bytes" => cfg.log_max_bytes.to_string(),
        "log_keep_files" => cfg.log_keep_files.to_string(),
        other => {
            return Err(AppError::config(format!("Unknown config key '{other}'")));
        }
    })
}

fn set_config_value(cfg: &mut AppConfig, key: &str, raw: &str) -> Result<()> {
    let parse_bool = |v: &str| -> Result<bool> {
        match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            _ => Err(AppError::config(format!(
                "Expected boolean for '{key}', got '{v}'"
            ))),
        }
    };
    let parse_u64 = |v: &str, min: u64| -> Result<u64> {
        let n: u64 = v
            .trim()
            .parse()
            .map_err(|_| AppError::config(format!("Expected integer for '{key}', got '{v}'")))?;
        if n < min {
            return Err(AppError::config(format!("'{key}' must be >= {min}")));
        }
        Ok(n)
    };

    match key {
        "mainland_acceleration" => cfg.mainland_acceleration = parse_bool(raw)?,
        "github_proxy" => cfg.github_proxy = raw.trim().to_string(),
        "proxy_url" => cfg.proxy_url = raw.trim().to_string(),
        "proxy_port" => {
            if !raw.trim().is_empty() {
                parse_u64(raw, 1)?;
            }
            cfg.proxy_port = raw.trim().to_string();
        }
        "proxy_username" => cfg.proxy_username = raw.to_string(),
        "proxy_password" => cfg.proxy_password = raw.to_string(),
        "pypi_mirror" => cfg.pypi_mirror = raw.trim().to_string(),
        "nodejs_mirror" => cfg.nodejs_mirror = raw.trim().to_string(),
        "npm_registry" => cfg.npm_registry = raw.trim().to_string(),
        "check_instance_update" => cfg.check_instance_update = parse_bool(raw)?,
        "ignore_external_path" => cfg.ignore_external_path = parse_bool(raw)?,
        "use_short_instance_id" => cfg.use_short_instance_id = parse_bool(raw)?,
        "lock_check_extension_whitelist" => cfg.lock_check_extension_whitelist = parse_bool(raw)?,
        "startup_timeout_secs" => cfg.startup_timeout_secs = parse_u64(raw, 5)?,
        "shutdown_timeout_secs" => cfg.shutdown_timeout_secs = parse_u64(raw, 1)?,
        "log_max_bytes" => cfg.log_max_bytes = parse_u64(raw, 1024 * 1024)?,
        "log_keep_files" => {
            cfg.log_keep_files = usize::try_from(parse_u64(raw, 1)?)
                .map_err(|_| AppError::config("log_keep_files out of range"))?;
        }
        other => return Err(AppError::config(format!("Unknown config key '{other}'"))),
    }
    Ok(())
}
