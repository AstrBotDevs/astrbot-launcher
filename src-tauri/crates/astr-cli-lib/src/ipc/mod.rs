pub mod client;
pub mod protocol;
pub mod transport;

pub use client::DaemonClient;
pub use protocol::{
    ClientEnvelope, ClientRequest, DaemonHealth, DaemonInfo, LogLine, PROTOCOL_VERSION,
    ServerEnvelope, ServerMessage, SignalTarget,
};
