//! Typed RPC helpers over the daemon request/response channel.

use crate::error::Result;
use crate::instance::types::RuntimeInstanceInfo;
use crate::instance::webui_session::WebuiSessionInfo;
use crate::progress::ProgressEvent;
use crate::runtime::spec::LaunchSpec;

use super::{DaemonClient, unexpected};
use crate::ipc::protocol::{
    ClientRequest, DaemonHealth, DaemonInfo, LogLine, ServerMessage, SignalTarget,
};

impl DaemonClient {
    pub async fn ping(&mut self) -> Result<DaemonInfo> {
        let msg = self.call(ClientRequest::Ping, &mut |_| {}).await?;
        match msg {
            ServerMessage::Pong {
                daemon_version,
                pid,
            } => Ok(DaemonInfo {
                health: DaemonHealth::Healthy,
                health_reason: None,
                transition: None,
                pid: Some(pid),
                daemon_version: Some(daemon_version),
                socket_name: String::new(),
            }),
            other => Err(unexpected("pong", &other)),
        }
    }

    pub async fn start(
        &mut self,
        spec: LaunchSpec,
        wait: bool,
        on_event: &mut (dyn FnMut(ProgressEvent) + Send),
    ) -> Result<RuntimeInstanceInfo> {
        let msg = self
            .call(ClientRequest::Start { spec, wait }, on_event)
            .await?;
        match msg {
            ServerMessage::Status { info } => Ok(info),
            other => Err(unexpected("status", &other)),
        }
    }

    pub async fn stop(
        &mut self,
        instance_id: &str,
        force: bool,
        wait: bool,
    ) -> Result<RuntimeInstanceInfo> {
        let msg = self
            .call(
                ClientRequest::Stop {
                    instance_id: instance_id.to_string(),
                    force,
                    wait,
                },
                &mut |_| {},
            )
            .await?;
        match msg {
            ServerMessage::Status { info } => Ok(info),
            other => Err(unexpected("status", &other)),
        }
    }

    pub async fn restart(
        &mut self,
        spec: LaunchSpec,
        wait: bool,
        on_event: &mut (dyn FnMut(ProgressEvent) + Send),
    ) -> Result<RuntimeInstanceInfo> {
        let msg = self
            .call(ClientRequest::Restart { spec, wait }, on_event)
            .await?;
        match msg {
            ServerMessage::Status { info } => Ok(info),
            other => Err(unexpected("status", &other)),
        }
    }

    pub async fn status(&mut self, instance_id: Option<&str>) -> Result<Vec<RuntimeInstanceInfo>> {
        let msg = tokio::time::timeout(
            super::PROBE_TIMEOUT,
            self.call(
                ClientRequest::Status {
                    instance_id: instance_id.map(ToOwned::to_owned),
                },
                &mut |_| {},
            ),
        )
        .await
        .map_err(|_| {
            crate::error::AppError::daemon_unavailable("Daemon status request timed out")
        })??;
        let rows = match msg {
            ServerMessage::StatusList { instances } => instances,
            other => return Err(unexpected("status_list", &other)),
        };
        if let Some(id) = instance_id
            && (rows.len() != 1 || rows[0].instance_id != id)
        {
            return Err(crate::error::AppError::daemon_unavailable(
                "Daemon returned an incomplete or mismatched instance status",
            ));
        }
        Ok(rows)
    }

    /// Resolve the OS process currently backing a daemon-managed instance.
    /// The daemon refuses with `InstanceNotRunning` unless it actively
    /// supervises the instance, keeping "is this process ours" a daemon-side
    /// decision exclusively.
    pub async fn signal_target(&mut self, instance_id: &str) -> Result<SignalTarget> {
        let msg = self
            .call(
                ClientRequest::SignalTarget {
                    instance_id: instance_id.to_string(),
                },
                &mut |_| {},
            )
            .await?;
        match msg {
            ServerMessage::SignalTarget(target) => Ok(target),
            other => Err(unexpected("signal_target", &other)),
        }
    }

    /// Exchange a passwordless WebUI session inside the daemon.
    pub async fn webui_session(&mut self, instance_id: &str) -> Result<WebuiSessionInfo> {
        let msg = self
            .call(
                ClientRequest::WebuiSession {
                    instance_id: instance_id.to_string(),
                },
                &mut |_| {},
            )
            .await?;
        match msg {
            ServerMessage::WebuiSession(info) => Ok(info),
            other => Err(unexpected("webui_session", &other)),
        }
    }

    /// Stream persisted and (optionally) live log lines for an instance.
    /// Runs until the daemon disconnects or the returned future is dropped
    /// (e.g. when the CLI receives Ctrl+C during `logs --follow`).
    pub async fn stream_logs(
        &mut self,
        instance_id: &str,
        tail: Option<usize>,
        follow: bool,
        on_line: &mut (dyn FnMut(LogLine) + Send),
    ) -> Result<()> {
        let id = self
            .send(ClientRequest::Logs {
                instance_id: instance_id.to_string(),
                tail,
                follow,
            })
            .await?;

        loop {
            let env = self.read_envelope().await?;
            if env.id != id {
                continue;
            }
            match env.message {
                ServerMessage::LogSnapshot { lines } => {
                    for line in lines {
                        on_line(line);
                    }
                    if !follow {
                        return Ok(());
                    }
                }
                ServerMessage::Log(line) => on_line(line),
                ServerMessage::Error(e) => return Err(e),
                other => return Err(unexpected("log_snapshot", &other)),
            }
        }
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        let msg = self.call(ClientRequest::Shutdown, &mut |_| {}).await?;
        match msg {
            ServerMessage::ShuttingDown => Ok(()),
            other => Err(unexpected("shutting_down", &other)),
        }
    }
}
