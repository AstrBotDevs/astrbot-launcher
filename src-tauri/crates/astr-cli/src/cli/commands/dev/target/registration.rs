//! A read-only registration plan, persisted only after interactive consent.
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use astr_cli_lib::error::{AppError, Result};
use astr_cli_lib::locking::FileLock;
use serde_json::{Value, json};
use uuid::Uuid;

use super::storage::{digest, read, snapshot, write_private};
use super::{CliContext, Endpoint, confirm, loopback, validate_token};

// Mirrors SDK DEFAULT_CAPABILITY_IDS and Core sdk_bridge/policy.py. Keep new
// and unknown IDs out of persistent grants until the Host policy is reviewed.
const DEFAULT_GRANTS: &[&str] = &[
    "assets.transfer",
    "models.inspect",
    "session.locale",
    "storage.kv",
];
const BASIC_GRANTS: &[&str] = &[
    "agent.run",
    "conversation.read",
    "conversation.write",
    "llm.modify",
    "llm.observe",
    "llm.tool.register",
    "message.modify",
    "message.observe",
    "message.receive",
    "message.send",
    "message.wait",
    "models.chat",
    "models.decision",
    "models.embed",
    "models.rerank",
    "models.synthesize",
    "models.transcribe",
    "persona.read",
    "plugin.inspect",
    "render.image",
    "service.call",
    "service.provide",
    "skill.provide",
    "web.route",
];
const FILENAME: &str = "sdk_bridge_external.json";

pub(super) struct Registration {
    pub endpoint: Endpoint,
    pub address: SocketAddr,
    pub token: Option<String>,
    pub name: String,
    pub first_slot: bool,
    fresh: bool,
    path: PathBuf,
    original: Option<Vec<u8>>,
    updated: Option<Value>,
    added: Vec<String>,
    schema: Option<Schema>,
}

impl Registration {
    pub fn changed(&self) -> bool {
        self.updated.is_some()
    }

    pub async fn apply(&self, ctx: &CliContext, id: &str, running: bool) -> Result<()> {
        let Some(updated) = &self.updated else {
            return Ok(());
        };
        let slot = updated["plugins"]
            .as_array()
            .and_then(|plugins| plugins.iter().find(|slot| slot["name"] == self.name))
            .ok_or_else(invalid)?;
        eprintln!(
            "Update {FILENAME} for instance {id:?}, external slot {:?} for {} at {}.",
            self.name,
            slot["plugin_id"],
            self.endpoint.url()
        );
        eprintln!("Registration file: {}", self.path.display());
        eprintln!(
            "Additional permissions: {:?}. The Runner will receive real events.",
            self.added
        );
        if let Some(schema) = &self.schema {
            eprintln!(
                "Core will keep a copy of the configuration schema at {}.",
                schema.relative
            );
        }
        if self.original.is_some() {
            eprintln!(
                "The previous registration will be backed up under data/config/sdk_bridge_backups."
            );
        }
        if !confirm("Trust this project and save its persistent external registration?")? {
            return Err(AppError::config(
                "Registration cancelled. No configuration was written.",
            ));
        }
        let rows = super::collect_status(ctx, Some(id)).await?;
        let current = rows
            .iter()
            .find(|row| row.id == id)
            .ok_or_else(|| AppError::instance_not_found(id))?;
        let expected = if running {
            super::InstanceState::Running
        } else {
            super::InstanceState::Stopped
        };
        if current.busy || current.state != expected || current.pending_auto_backup {
            return Err(AppError::instance_busy(
                id,
                "Instance state changed during confirmation. Retry registration.",
            ));
        }
        // Do not hold the instance lock during prompts or while starting Core.
        let _lock = FileLock::try_acquire_instance(&ctx.paths, id)?;
        if !ctx.manifest()?.instances.contains_key(id) {
            return Err(AppError::instance_not_found(id));
        }
        self.save(ctx.paths.root(), updated)?;
        eprintln!(
            "Registration saved. Core must load it before the connection can be established."
        );
        Ok(())
    }

    fn save(&self, base: &Path, updated: &Value) -> Result<()> {
        let config = self.path.parent().ok_or_else(invalid)?;
        let ensure_current = || {
            if read(base, &self.path)? != self.original {
                return Err(AppError::config(
                    "External registration changed during confirmation. Retry to review the latest configuration.",
                ));
            }
            if self.fresh {
                check_unused_config(config, &self.name)?;
            }
            Ok(())
        };
        ensure_current()?;
        if let Some(schema) = &self.schema {
            let project = schema.source.parent().ok_or_else(invalid)?;
            if read(project, &schema.source)?.as_deref() != Some(&schema.bytes) {
                return Err(AppError::config(
                    "Project schema changed. Retry to review the new schema.",
                ));
            }
            snapshot(base, &config.join(&schema.relative), &schema.bytes)?;
        }
        if let Some(bytes) = &self.original {
            let backup = config
                .join("sdk_bridge_backups")
                .join(format!("{}.json", digest(&[bytes])));
            snapshot(base, &backup, bytes)?;
        }
        ensure_current()?;
        write_private(base, &self.path, updated)
    }
}

fn invalid() -> AppError {
    AppError::config(
        "Invalid sdk_bridge_external.json. Check listen and the name, plugin_id, url, token and capabilities of each slot.",
    )
}

fn slot_name(name: &str) -> Result<&str> {
    if name.is_empty()
        || matches!(name, "." | "..")
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || name.ends_with([' ', '.'])
    {
        return Err(AppError::config("Invalid external plugin slot name."));
    }
    Ok(name)
}

// Mirror Core's remote installation guard: never hand old settings or secrets
// to a new Runner that happens to use a previous installation's name.
fn check_unused_config(config: &Path, name: &str) -> Result<()> {
    if config.join(format!("{name}_config.json")).try_exists()? {
        return Err(AppError::config(
            "This plugin name has an existing configuration. Choose a different name or a clean development instance.",
        ));
    }
    Ok(())
}

// Never include the input URL in diagnostics: a malformed entry can have
// embedded credentials. Managed tokens stay on loopback, without DNS or proxies.
fn local_address(value: &str) -> Result<SocketAddr> {
    let error = || {
        AppError::config(
            "A managed Runner requires a loopback address with an explicit port, e.g. 127.0.0.1:6196.",
        )
    };
    let address = if let Some(port) = value.strip_prefix("localhost:") {
        loopback(Some(port.parse().map_err(|_| error())?))
    } else {
        value.parse::<SocketAddr>().map_err(|_| error())?
    };
    if !address.ip().is_loopback() || address.port() == 0 || value.contains(['%', '+']) {
        return Err(error());
    }
    Ok(address)
}

fn runner_address(raw: &str) -> Result<SocketAddr> {
    let value = raw.strip_prefix("ws://").ok_or_else(|| {
        AppError::config("Expected a local Runner URL such as ws://127.0.0.1:6196.")
    })?;
    local_address(value.strip_suffix('/').unwrap_or(value))
}

pub(super) fn prepare(
    ctx: &CliContext,
    id: &str,
    root: &Path,
    report: &Value,
    port: Option<u16>,
) -> Result<Registration> {
    let core = ctx.paths.instance_core_dir(id);
    let path = core.join("data/config").join(FILENAME);
    let original = read(ctx.paths.root(), &path)?;
    let bridge = core.join("astrbot/core/star/sdk_bridge");
    if !bridge.join("ws_listener.py").is_file() {
        return Err(AppError::config(
            "No deployed SDK Bridge found. Start or upgrade the instance first, or omit --instance to run a standalone listener.",
        ));
    }
    // Only the updated Core can dial out to the Runner. A legacy deployment
    // owns the listener, even when creating its first registration.
    let supports_url = bridge.join("pairing.py").try_exists()?;
    let result = plan(path, original, root, report, supports_url, port)?;
    if core.join("data/plugins").join(&result.name).try_exists()?
        || core
            .join("astrbot/builtin_stars")
            .join(&result.name)
            .try_exists()?
    {
        return Err(AppError::config(
            "An installed plugin already uses this slot. Choose a development instance without that installation.",
        ));
    }
    Ok(result)
}

fn plan(
    path: PathBuf,
    original: Option<Vec<u8>>,
    root: &Path,
    report: &Value,
    supports_url: bool,
    port: Option<u16>,
) -> Result<Registration> {
    let mut config: Value = match &original {
        None => json!({}),
        Some(bytes) => serde_json::from_slice(bytes).map_err(|_| invalid())?,
    };
    let config_obj = config.as_object_mut().ok_or_else(invalid)?;
    let listen = match config_obj.get("listen") {
        Some(v) => v.as_str().ok_or_else(invalid)?,
        None => "127.0.0.1:6195",
    }
    .to_owned();
    let plugins = config_obj
        .entry("plugins")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(invalid)?;
    let plugin_id = report["plugin_id"].as_str().ok_or_else(invalid)?;
    let name = slot_name(report["name"].as_str().ok_or_else(invalid)?)?;
    let mut names = HashSet::new();
    let mut tokens = HashSet::new();
    let mut addresses = HashSet::new();
    let mut found = None;
    for (index, slot) in plugins.iter().enumerate() {
        let current_name = slot_name(slot["name"].as_str().ok_or_else(invalid)?)?;
        let current_id = slot["plugin_id"].as_str().ok_or_else(invalid)?;
        if !names.insert(current_name.to_lowercase()) || current_id.is_empty() {
            return Err(invalid());
        }
        let token = slot
            .get("token")
            .map_or(Ok(""), |v| v.as_str().ok_or_else(invalid))?;
        if let Some(value) = slot.get("url").filter(|url| !url.is_null()) {
            let url = value
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            if !token.is_empty() {
                validate_token(token)?;
            }
            if current_id != plugin_id
                && let Ok(addr) = runner_address(url)
            {
                addresses.insert(addr);
            }
        } else {
            validate_token(token)?;
            if !tokens.insert(token) {
                return Err(invalid());
            }
        }
        if current_id == plugin_id {
            if found.replace(index).is_some() {
                return Err(AppError::config(
                    "More than one slot matches this plugin. Resolve the ambiguity in Core.",
                ));
            }
        } else if current_name.eq_ignore_ascii_case(name)
            || current_id.eq_ignore_ascii_case(plugin_id)
        {
            return Err(AppError::config(
                "External slot identity conflict. Check the installation name and lowercase author/name in Core.",
            ));
        }
    }
    let first_slot = tokens.is_empty();
    let fresh = found.is_none();
    if fresh {
        check_unused_config(path.parent().ok_or_else(invalid)?, name)?;
    }
    let index = found.unwrap_or_else(|| {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut slot = json!({
            "name": name, "plugin_id": plugin_id, "token": token,
            "capabilities": [], "version": report["version"],
        });
        if supports_url {
            slot["url"] = json!(format!("ws://{}", loopback(port)));
        }
        plugins.push(slot);
        plugins.len() - 1
    });
    let slot = &mut plugins[index];
    let name = slot["name"].as_str().ok_or_else(invalid)?.to_owned();
    let token = slot["token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let (endpoint, address) = if let Some(raw) = slot.get("url").filter(|url| !url.is_null()) {
        if !supports_url {
            return Err(AppError::config(
                "This registration needs a Core that can connect to a listening Runner. Upgrade the instance first.",
            ));
        }
        let address = runner_address(raw.as_str().ok_or_else(invalid)?)?;
        if port.is_some_and(|value| value != address.port()) {
            return Err(AppError::config(
                "The registered Runner URL has a different port. Omit --port to use the registered address.",
            ));
        }
        if addresses.contains(&address)
            || (!first_slot && local_address(&listen).ok() == Some(address))
        {
            return Err(AppError::config(
                "This endpoint is already registered for another plugin or Core listener. Choose a separate --port.",
            ));
        }
        (Endpoint::Listen(address), address)
    } else {
        if port.is_some() {
            return Err(AppError::config(
                "This registration uses Core's shared listener. Omit --port to use the registered endpoint.",
            ));
        }
        let address = local_address(&listen)?;
        (Endpoint::Connect(format!("ws://{address}")), address)
    };
    let grants = slot
        .as_object_mut()
        .ok_or_else(invalid)?
        .entry("capabilities")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(invalid)?;
    if grants.iter().any(|grant| !grant.is_string()) {
        return Err(invalid());
    }
    let mut added = Vec::new();
    for value in report["required"].as_array().ok_or_else(invalid)? {
        let grant = value.as_str().ok_or_else(invalid)?;
        if grant == "plugin.reload"
            && (!grants.contains(value)
                || !has_reload_policy(path.parent().ok_or_else(invalid)?, plugin_id, &name)?)
        {
            return Err(AppError::config(
                "plugin.reload requires an explicit slot grant and allowed targets in sdk_bridge_grants.json. Configure both in Core before connecting.",
            ));
        }
        if DEFAULT_GRANTS.contains(&grant) || grants.contains(value) {
            continue;
        }
        if !BASIC_GRANTS.contains(&grant) {
            return Err(AppError::config(format!(
                "Cannot grant unknown capability {grant:?}. Check metadata.yaml and the Core policy before registering this slot manually."
            )));
        }
        grants.push(value.clone());
        added.push(grant.to_owned());
    }

    let schema = reconcile_schema(path.parent().ok_or_else(invalid)?, root, report, slot)?;
    Ok(Registration {
        first_slot,
        fresh,
        name,
        token,
        endpoint,
        address,
        path,
        original,
        updated: (fresh || !added.is_empty() || schema.is_some()).then_some(config),
        added,
        schema,
    })
}

// Core's only special grant currently requires an explicit per-installation
// policy. Never create it, or grant plugin.reload on a user's behalf.
fn has_reload_policy(config: &Path, plugin_id: &str, name: &str) -> Result<bool> {
    let Some(bytes) = read(config, &config.join("sdk_bridge_grants.json"))? else {
        return Ok(false);
    };
    let policy: Value = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::config("Invalid sdk_bridge_grants.json."))?;
    let caller = &policy[plugin_id];
    let Some(targets) = caller["plugin.reload"].as_array() else {
        return Ok(false);
    };
    Ok(caller["installation"] == name
        && targets.iter().all(|target| {
            target
                .as_str()
                .is_some_and(|id| id.matches('/').count() == 1)
        })
        && targets.iter().any(|target| target != plugin_id))
}

struct Schema {
    source: PathBuf,
    relative: String,
    bytes: Vec<u8>,
}

fn schema_path(bytes: &[u8]) -> String {
    format!("sdk_bridge_schemas/{}.json", digest(&[bytes]))
}

// Core resolves config_schema_path against data/config. Only change the
// reference to a CLI-managed snapshot. Never overwrite a manually set schema.
fn reconcile_schema(
    config: &Path,
    root: &Path,
    report: &Value,
    slot: &mut Value,
) -> Result<Option<Schema>> {
    let source = root.join(match report["config_schema"].as_str() {
        Some("_conf_schema.json") => "_conf_schema.json",
        _ => "config.schema.json",
    });
    let local = read(root, &source)?;
    let conflict = || {
        AppError::config(
            "Registered config_schema_path is missing or differs from this project. Review the schema in Core before connecting.",
        )
    };
    if let Some(value) = slot.get("config_schema_path") {
        let path = value.as_str().ok_or_else(invalid)?;
        let existing = config.join(path);
        if !existing.is_file() {
            return Err(conflict());
        }
        let Some(bytes) = &local else {
            return Ok(None);
        };
        if existing.canonicalize()? == source.canonicalize()? {
            return Ok(None);
        }
        let saved = read(config, &existing)
            .map_err(|_| conflict())?
            .ok_or_else(conflict)?;
        let parse = |raw: &[u8]| -> Result<Value> {
            serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw))
                .map_err(|_| conflict())
        };
        if parse(&saved)? == parse(bytes)? {
            return Ok(None);
        }
        if path != schema_path(&saved) {
            return Err(conflict());
        }
    }
    let Some(bytes) = local else {
        return Ok(None);
    };
    let relative = schema_path(&bytes);
    slot["config_schema_path"] = json!(relative);
    Ok(Some(Schema {
        source,
        relative,
        bytes,
    }))
}

#[cfg(test)]
mod tests;
