//! Per-connection IPC handshake, authentication, request dispatch, and log streaming.

use std::sync::Arc;

use tokio::io::{BufReader, BufWriter};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::error::{AppError, Result};
use crate::ipc::protocol::{
    ClientEnvelope, ClientRequest, LogLine, PROTOCOL_VERSION, ServerEnvelope, ServerMessage,
};
use crate::ipc::transport::{read_json_line, write_server_envelope};
use crate::supervisor::Supervisor;
use crate::supervisor::logs::read_logs_from_disk;

type SharedWriter =
    Arc<AsyncMutex<BufWriter<tokio::io::WriteHalf<interprocess::local_socket::tokio::Stream>>>>;

pub(super) async fn handle_connection(
    stream: interprocess::local_socket::tokio::Stream,
    supervisor: Arc<Supervisor>,
    token: String,
    conn_shutdown: &mut watch::Receiver<bool>,
    shutdown_trigger: watch::Sender<bool>,
) -> Result<()> {
    let (read_half, write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let writer = Arc::new(AsyncMutex::new(BufWriter::new(write_half)));

    // Handshake: id 0 Hello (send_msg flushes the BufWriter).
    send_msg(
        &writer,
        0,
        ServerMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
        },
    )
    .await?;

    while !*conn_shutdown.borrow() {
        let envelope: ClientEnvelope = tokio::select! {
            _ = conn_shutdown.changed() => break,
            res = read_json_line(&mut reader) => match res? {
                Some(env) => env,
                None => break,
            },
        };

        let id = envelope.id;
        if envelope.version != PROTOCOL_VERSION {
            let err = AppError::protocol_mismatch(envelope.version, PROTOCOL_VERSION);
            let _ = send_msg(&writer, id, ServerMessage::Error(err)).await;
            break;
        }
        if !constant_time_eq(envelope.token.as_bytes(), token.as_bytes()) {
            let err = AppError::daemon_unavailable("Unauthorized daemon token");
            let _ = send_msg(&writer, id, ServerMessage::Error(err)).await;
            break;
        }

        match envelope.request {
            ClientRequest::Ping => {
                send_msg(
                    &writer,
                    id,
                    ServerMessage::Pong {
                        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                        pid: std::process::id(),
                    },
                )
                .await?;
            }
            ClientRequest::Status { instance_id } => {
                let list = supervisor.status(instance_id.as_deref());
                send_msg(&writer, id, ServerMessage::StatusList { instances: list }).await?;
            }
            ClientRequest::SignalTarget { instance_id } => {
                let msg = match supervisor.signal_target(&instance_id) {
                    Ok(target) => ServerMessage::SignalTarget(target),
                    Err(e) => ServerMessage::Error(e),
                };
                send_msg(&writer, id, msg).await?;
            }
            ClientRequest::WebuiSession { instance_id } => {
                let msg = match supervisor.webui_session(&instance_id).await {
                    Ok(info) => ServerMessage::WebuiSession(info),
                    Err(e) => ServerMessage::Error(e),
                };
                send_msg(&writer, id, msg).await?;
            }
            ClientRequest::Start { spec, wait } => {
                let sup = Arc::clone(&supervisor);
                let msg = run_with_event_forwarding(&writer, id, |events| async move {
                    sup.start(spec, wait, &events).await
                })
                .await?;
                send_msg(&writer, id, msg).await?;
            }
            ClientRequest::Restart { spec, wait } => {
                let sup = Arc::clone(&supervisor);
                let msg = run_with_event_forwarding(&writer, id, |events| async move {
                    sup.restart(spec, wait, &events).await
                })
                .await?;
                send_msg(&writer, id, msg).await?;
            }
            ClientRequest::Stop {
                instance_id,
                force,
                wait,
            } => {
                let msg = match supervisor.stop(&instance_id, force, wait).await {
                    Ok(info) => ServerMessage::Status { info },
                    Err(e) => ServerMessage::Error(e),
                };
                send_msg(&writer, id, msg).await?;
            }
            ClientRequest::Logs {
                instance_id,
                tail,
                follow,
            } => {
                handle_logs(
                    &writer,
                    id,
                    &supervisor,
                    &instance_id,
                    tail,
                    follow,
                    conn_shutdown,
                )
                .await?;
            }
            ClientRequest::Shutdown => {
                send_msg(&writer, id, ServerMessage::ShuttingDown).await?;
                let _ = shutdown_trigger.send(true);
            }
        }
    }

    Ok(())
}

/// Bridge the supervisor's [`EventSink`] seam onto this connection's IPC
/// stream: progress events become `ServerMessage::Progress` frames forwarded
/// while `f` runs. The forwarding task exits once `f` completes — its sink
/// (the channel's only sender) is dropped with the future, after which the
/// channel delivers every queued frame and then closes — and the caller
/// awaits the task before writing the terminal response, so the final frame
/// can never overtake the last progress event.
async fn run_with_event_forwarding<F, Fut>(
    writer: &SharedWriter,
    id: u64,
    f: F,
) -> Result<ServerMessage>
where
    F: FnOnce(IpcProgressSink) -> Fut,
    Fut: std::future::Future<Output = Result<crate::instance::types::RuntimeInstanceInfo>>,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMessage>();
    let sink = IpcProgressSink(tx);
    let fwd_writer = Arc::clone(writer);
    let forwarder = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if send_msg(&fwd_writer, id, msg).await.is_err() {
                break;
            }
        }
    });

    let result = f(sink).await;
    let _ = forwarder.await;

    Ok(match result {
        Ok(info) => ServerMessage::Status { info },
        Err(e) => ServerMessage::Error(e),
    })
}

/// Adapts the sync [`EventSink::emit`] seam to the async IPC writer via an
/// unbounded channel; the forwarder task above owns the actual writes.
struct IpcProgressSink(mpsc::UnboundedSender<ServerMessage>);

impl crate::progress::EventSink for IpcProgressSink {
    fn emit(&self, event: crate::progress::ProgressEvent) {
        let _ = self.0.send(ServerMessage::Progress(event));
    }
}

async fn send_msg(writer: &SharedWriter, id: u64, msg: ServerMessage) -> Result<()> {
    let mut guard = writer.lock().await;
    write_server_envelope(&mut *guard, &ServerEnvelope::new(id, msg)).await?;
    tokio::io::AsyncWriteExt::flush(&mut *guard)
        .await
        .map_err(|e| AppError::daemon_unavailable(format!("Failed to flush IPC response: {e}")))
}

async fn handle_logs(
    writer: &SharedWriter,
    id: u64,
    supervisor: &Arc<Supervisor>,
    instance_id: &str,
    tail: Option<usize>,
    follow: bool,
    conn_shutdown: &mut watch::Receiver<bool>,
) -> Result<()> {
    crate::config::validate_instance_id(instance_id)?;
    let count = tail.unwrap_or(100);

    if follow {
        // Subscribe before reading the snapshot so no lines written in between are lost.
        let log_dir = supervisor.paths.instance_logs_dir(instance_id);
        let mut rx = supervisor.logs.subscribe_or_init(&log_dir, instance_id)?;

        let initial = supervisor
            .logs
            .tail_in_memory(instance_id, count)
            .unwrap_or_else(|| read_logs_from_disk(&log_dir, count).unwrap_or_default());
        send_msg(writer, id, ServerMessage::LogSnapshot { lines: initial }).await?;

        loop {
            tokio::select! {
                _ = conn_shutdown.changed() => break,
                recv = rx.recv() => {
                    match recv {
                        Ok(line) => {
                            if send_msg(writer, id, ServerMessage::Log(line)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            let line = LogLine {
                                timestamp: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                                stream: "daemon".to_string(),
                                message: format!("... skipped {n} log lines (slow consumer) ..."),
                                replay: false,
                            };
                            let _ = send_msg(writer, id, ServerMessage::Log(line)).await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    } else {
        let lines = supervisor
            .logs
            .tail_in_memory(instance_id, count)
            .map(Ok)
            .unwrap_or_else(|| {
                read_logs_from_disk(&supervisor.paths.instance_logs_dir(instance_id), count)
            })?;
        send_msg(writer, id, ServerMessage::LogSnapshot { lines }).await?;
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
