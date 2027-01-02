//! A standalone Runner listens locally. Managed connections follow the Core
//! registration, including older installations where Core owns the listener.
mod registration;
mod storage;
#[cfg(test)]
mod tests;

use std::io::{self, IsTerminal as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use astr_cli_lib::dev::TOKEN;
use astr_cli_lib::error::{AppError, Result};
use astr_cli_lib::instance::types::InstanceState;
use astr_cli_lib::ipc::DaemonClient;
use astr_cli_lib::locking::FileLock;
use astr_cli_lib::ops::{collect_status, restart_instance, start_instance};
use reqwest::Url;
use serde_json::Value;

use crate::cli::context::{CliContext, OutputFormat};

pub(super) const DEFAULT_PORT: u16 = 6196;

#[derive(Clone)]
pub(super) enum Endpoint {
    Listen(SocketAddr),
    // Legacy managed slots without a Runner URL expect an outbound connection.
    Connect(String),
}

impl Endpoint {
    fn url(&self) -> String {
        match self {
            Self::Listen(address) => format!("ws://{address}"),
            Self::Connect(url) => url.clone(),
        }
    }
}

enum Launch {
    Start,
    Restart,
}

// Deliberately no Debug or Serialize: the Runner token must not enter diagnostics.
pub(super) struct Target {
    pub endpoint: Endpoint,
    pub token: Option<String>,
    pending_launch: Option<Launch>,
    pub instance: Option<String>,
    slot: Option<String>,
    _lease: Option<FileLock>,
}

impl Target {
    /// Core only retries a connection after its first successful handshake.
    /// Start it after the SDK listener has bound to avoid missing that handshake.
    pub(super) async fn on_listening(&self, ctx: &CliContext) -> Result<()> {
        if let (Some(action), Some(id)) = (&self.pending_launch, &self.instance) {
            action.run(ctx, id).await?;
        }
        Ok(())
    }

    /// Core is the only authority on successful registration. Do not infer it
    /// from the Runner's exit code, a WebSocket upgrade, or arbitrary output.
    pub async fn status(&self, ctx: &CliContext) -> Option<String> {
        let id = self.instance.as_deref()?;
        let slot = self.slot.as_ref()?;
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut daemon = DaemonClient::connect_existing(&ctx.paths).await.ok()??;
            let session = daemon.webui_session(id).await.ok()?;
            dashboard_state(session.port, &session.token?, slot).await
        })
        .await
        .ok()
        .flatten()
    }
}

async fn dashboard_state(port: u16, jwt: &str, slot: &str) -> Option<String> {
    let mut url = Url::parse(&format!("http://127.0.0.1:{port}/api/v1/plugins")).ok()?;
    url.path_segments_mut().ok()?.push(slot).push("runtime");
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?
        .get(url)
        .bearer_auth(jwt)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    runtime_state(&response.json::<Value>().await.ok()?)
}

fn runtime_state(response: &Value) -> Option<String> {
    if response["status"] == "error" {
        return None;
    }
    let data = response.get("data")?;
    if let Some(transport) = data.pointer("/runner/transport")
        && transport != "websocket"
    {
        return None;
    }
    match data.get("state")?.as_str()? {
        state @ ("waiting_connection" | "waiting_dependency" | "starting" | "ready"
        | "disconnected" | "stopped" | "circuit_open" | "failed") => Some(state.to_owned()),
        _ => None,
    }
}

fn loopback(port: Option<u16>) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port.unwrap_or(DEFAULT_PORT)))
}

fn validate_token(raw: &str) -> Result<()> {
    if raw.is_empty() || !raw.bytes().all(|c| c.is_ascii_graphic()) {
        return Err(AppError::config(
            "Invalid Runner bearer token. Use printable ASCII without spaces.",
        ));
    }
    Ok(())
}

fn standalone(port: Option<u16>) -> Result<Target> {
    let token = match std::env::var(TOKEN) {
        Ok(value) if !value.is_empty() => {
            validate_token(&value)?;
            Some(value)
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(AppError::config("ASTRBOT_RUNNER_TOKEN must be ASCII."));
        }
        _ => None,
    };
    Ok(Target {
        endpoint: Endpoint::Listen(loopback(port)),
        token,
        instance: None,
        pending_launch: None,
        slot: None,
        _lease: None,
    })
}

fn interactive(ctx: &CliContext) -> bool {
    ctx.format == OutputFormat::Human
        && !ctx.assume_yes
        && !ctx.quiet
        && std::env::var_os("CI").is_none()
        && io::stdin().is_terminal()
        && io::stderr().is_terminal()
}

fn prompt(question: &str) -> Result<String> {
    eprint!("{question} ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

fn confirm(question: &str) -> Result<bool> {
    let reply = prompt(&format!("{question} [y/N]"))?;
    Ok(reply.eq_ignore_ascii_case("y") || reply.eq_ignore_ascii_case("yes"))
}

pub(super) async fn resolve(
    ctx: &CliContext,
    root: &Path,
    report: &Value,
    instance: Option<&str>,
    port: Option<u16>,
) -> Result<Target> {
    if port == Some(0) {
        return Err(AppError::config("Expected --port between 1 and 65535."));
    }
    let Some(id) = instance else {
        return standalone(port);
    };
    let tty = interactive(ctx);
    let plugin_id = report["plugin_id"]
        .as_str()
        .ok_or_else(|| AppError::config("Missing plugin identity"))?;
    let row = collect_status(ctx, Some(id))
        .await?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| AppError::instance_not_found(id))?;
    if row.busy
        || row.pending_auto_backup
        || !matches!(row.state, InstanceState::Running | InstanceState::Stopped)
    {
        return Err(AppError::instance_busy(
            id,
            "The instance is busy, changing state, unavailable, or has an interrupted upgrade. Check 'astr instance list'.",
        ));
    }
    let running = row.state == InstanceState::Running;
    if !running && !tty {
        return Err(AppError::instance_not_running(id));
    }
    let lease_key = storage::digest(&[id.as_bytes(), &[0], plugin_id.as_bytes()]);
    let lease = FileLock::try_acquire(&ctx.paths, &format!("plugin-dev-{lease_key}"))?;
    let registration = registration::prepare(ctx, id, root, report, port)?;
    let mut target = Target {
        instance: Some(id.to_owned()),
        endpoint: registration.endpoint.clone(),
        token: registration.token.clone(),
        pending_launch: None,
        slot: Some(registration.name.clone()),
        _lease: Some(lease),
    };
    if running {
        match target.status(ctx).await.as_deref() {
            Some("ready") => {
                return Err(AppError::instance_busy(
                    id,
                    "Core already has an active Runner for this plugin. Stop that Runner before connecting.",
                ));
            }
            Some("circuit_open" | "failed") if matches!(target.endpoint, Endpoint::Connect(_)) => {
                return Err(AppError::config(
                    "The plugin failed or its circuit is open. Reload this plugin in Core and retry.",
                ));
            }
            _ => {}
        }
    }
    if registration.changed() && !tty {
        return Err(AppError::config(
            "Registration or additional grants required. Run interactively without --yes or configure sdk_bridge_external.json in Core first.",
        ));
    }
    // Check the listener before committing a new URL to Core. A shared
    // reverse listener may already serve other plugins while Core is running.
    if !running || registration.changed() {
        if matches!(target.endpoint, Endpoint::Listen(_)) || !running || registration.first_slot {
            let addr = registration.address;
            astr_cli_lib::proc::check_port_available(&addr.ip().to_string(), addr.port()).await?;
        }
        if registration.changed() {
            registration.apply(ctx, id, running).await?;
        }
        let launch = Launch::confirm(ctx, id, running)?;
        match target.endpoint {
            Endpoint::Listen(_) => target.pending_launch = Some(launch),
            Endpoint::Connect(_) => launch.run(ctx, id).await?,
        }
    }
    Ok(target)
}

impl Launch {
    fn confirm(ctx: &CliContext, id: &str, running: bool) -> Result<Self> {
        let action = if running { "Restart" } else { "Start" };
        if !interactive(ctx)
            || !confirm(&format!(
                "{action} managed instance {id:?} now? This may deploy dependencies and affects all its plugins."
            ))?
        {
            return Err(AppError::config(format!(
                "No start or restart performed. {action} the instance manually before retrying."
            )));
        }
        Ok(if running { Self::Restart } else { Self::Start })
    }

    async fn run(&self, ctx: &CliContext, id: &str) -> Result<()> {
        match self {
            Self::Restart => restart_instance(ctx, id, true, &mut |_| {}).await?,
            Self::Start => start_instance(ctx, id, true, &mut |_| {}).await?,
        };
        Ok(())
    }
}
