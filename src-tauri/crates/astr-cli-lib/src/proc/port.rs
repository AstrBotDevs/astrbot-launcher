//! TCP port discovery, availability checks, and listener PID lookup.

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs as _};
use std::path::PathBuf;

use crate::error::{AppError, Result};

use super::identity::can_signal_expected_process;
#[cfg(unix)]
use super::libc_api;
#[cfg(target_os = "windows")]
use super::win_api;

/// Find PIDs listening on `port` (IPv4 and IPv6 TCP) whose executable matches
/// `allowed_executables`.
///
/// This is a read-only query: passing an empty `allowed_executables` slice
/// returns all listener PIDs (excluding System Idle PID 0). Signaling remains
/// strictly guarded by [`can_signal_expected_process`], which denies empty
/// allowlists.
pub fn find_pids_listening_on_port(port: u16, allowed_executables: &[PathBuf]) -> Vec<u32> {
    if port == 0 {
        return Vec::new();
    }

    #[cfg(target_os = "windows")]
    let candidates = win_api::get_pids_on_port(port);
    #[cfg(unix)]
    let candidates = libc_api::find_pids_on_port(port);
    #[cfg(not(any(target_os = "windows", unix)))]
    let candidates: Vec<u32> = Vec::new();

    if allowed_executables.is_empty() {
        return candidates;
    }

    let mut matched: Vec<u32> = candidates
        .into_iter()
        .filter(|&pid| can_signal_expected_process(pid, allowed_executables))
        .collect();
    matched.sort_unstable();
    matched.dedup();
    matched
}

/// Resolve a bindable IP for `host`, falling back to `127.0.0.1`.
pub(crate) fn resolve_host_ip(host: &str) -> IpAddr {
    let trimmed = host.trim();
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return ip;
    }
    if let Ok(mut addrs) = (trimmed, 0).to_socket_addrs()
        && let Some(addr) = addrs.next()
    {
        return addr.ip();
    }
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// Pick an available TCP port on `host`.
pub fn find_available_port(host: &str) -> Result<u16> {
    let ip = resolve_host_ip(host);
    if let Ok(listener) = std::net::TcpListener::bind((ip, 0))
        && let Ok(addr) = listener.local_addr()
    {
        return Ok(addr.port());
    }

    portpicker::pick_unused_port().ok_or_else(|| AppError::process("No available port found"))
}

/// Check whether `host:port` can be bound for TCP listening.
pub async fn check_port_available(host: &str, port: u16) -> Result<()> {
    tokio::net::TcpListener::bind((host, port))
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => AppError::port_occupied(port),
            _ => AppError::invalid_host(format!("{host}: {e}")),
        })?;
    Ok(())
}
