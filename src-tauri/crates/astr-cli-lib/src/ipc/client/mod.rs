//! Daemon client: connection, version handshake, on-demand spawn, and RPC calls.

mod connect;
mod rpc;

pub use connect::PROBE_TIMEOUT;

use interprocess::local_socket::tokio::Stream;
use tokio::io::{BufReader, BufWriter, ReadHalf, WriteHalf};

use crate::error::{AppError, Result};

use super::protocol::{
    ClientEnvelope, ClientRequest, PROTOCOL_VERSION, ServerEnvelope, ServerMessage,
};
use super::transport::{read_json_line, write_client_envelope};
use crate::progress::ProgressEvent;

pub struct DaemonClient {
    reader: BufReader<ReadHalf<Stream>>,
    writer: BufWriter<WriteHalf<Stream>>,
    token: String,
    next_id: u64,
}

impl DaemonClient {
    fn next_envelope(&mut self, request: ClientRequest) -> ClientEnvelope {
        let id = self.next_id;
        self.next_id += 1;
        ClientEnvelope {
            version: PROTOCOL_VERSION,
            id,
            token: self.token.clone(),
            request,
        }
    }

    async fn send(&mut self, request: ClientRequest) -> Result<u64> {
        let env = self.next_envelope(request);
        let id = env.id;
        write_client_envelope(&mut self.writer, &env).await?;
        tokio::io::AsyncWriteExt::flush(&mut self.writer)
            .await
            .map_err(|e| AppError::daemon_unavailable(format!("Failed to flush request: {e}")))?;
        Ok(id)
    }

    async fn read_envelope(&mut self) -> Result<ServerEnvelope> {
        let env: ServerEnvelope = read_json_line(&mut self.reader)
            .await?
            .ok_or_else(|| AppError::daemon_unavailable("Daemon closed the connection"))?;
        Ok(env)
    }

    async fn read_message(&mut self) -> Result<ServerMessage> {
        Ok(self.read_envelope().await?.message)
    }

    /// Send a request and wait for the terminal response, invoking `on_event`
    /// for each progress frame the server streams during the operation. (The
    /// server only streams `Progress` outside `Logs` requests; log lines go
    /// through [`Self::stream_logs`].)
    pub async fn call(
        &mut self,
        request: ClientRequest,
        on_event: &mut (dyn FnMut(ProgressEvent) + Send),
    ) -> Result<ServerMessage> {
        let id = self.send(request).await?;
        loop {
            let env = self.read_envelope().await?;
            if env.id != id {
                log::debug!(
                    "Ignoring mismatched IPC response id {} (expected {})",
                    env.id,
                    id
                );
                continue;
            }
            match env.message {
                ServerMessage::Progress(ev) => on_event(ev),
                ServerMessage::Error(e) => return Err(e),
                terminal => return Ok(terminal),
            }
        }
    }
}

fn unexpected(expected: &str, got: &ServerMessage) -> AppError {
    AppError::daemon_unavailable(format!("Expected {expected} from daemon, got {got:?}"))
}
