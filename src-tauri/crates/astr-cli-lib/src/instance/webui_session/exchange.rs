//! Loopback HTTP exchange of the per-launch desktop secret for a dashboard JWT.

use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use serde::Deserialize;

const DESKTOP_SESSION_PATH: &str = "/api/v1/auth/desktop-session";
const DESKTOP_SESSION_HEADER: &str = "X-AstrBot-Desktop-Session";
const TOTAL_FETCH_TIMEOUT: Duration = Duration::from_secs(6);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_RETRY_DELAY: Duration = Duration::from_millis(300);
const LOOPBACK_HOSTS: &[&str] = &["127.0.0.1", "[::1]"];

#[derive(Debug, Deserialize)]
struct SessionEnvelope {
    #[serde(default)]
    data: Option<SessionData>,
}

#[derive(Debug, Deserialize)]
struct SessionData {
    token: Option<String>,
    username: Option<String>,
}

/// Exchange the per-launch secret for a dashboard session over loopback.
pub async fn fetch_desktop_session(port: u16, secret: &str) -> Option<(String, String)> {
    fetch_desktop_session_with_config(
        port,
        secret,
        LOOPBACK_HOSTS,
        TOTAL_FETCH_TIMEOUT,
        REQUEST_TIMEOUT,
        CONNECT_RETRY_DELAY,
    )
    .await
}

pub(super) async fn fetch_desktop_session_with_config(
    port: u16,
    secret: &str,
    hosts: &[&str],
    total_timeout: Duration,
    request_timeout: Duration,
    retry_delay: Duration,
) -> Option<(String, String)> {
    let client = Client::builder().no_proxy().build().ok()?;
    let deadline = Instant::now() + total_timeout;

    loop {
        let mut saw_transient_error = false;

        for host in hosts {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                log::warn!(
                    "Timed out after {:?} exchanging desktop session on port {port}; falling back to manual login",
                    total_timeout
                );
                return None;
            }

            let attempt_timeout = remaining.min(request_timeout);
            let url = format!("http://{host}:{port}{DESKTOP_SESSION_PATH}");
            let response = match client
                .post(&url)
                .header(DESKTOP_SESSION_HEADER, secret)
                .json(&serde_json::json!({}))
                .timeout(attempt_timeout)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    log::debug!("Desktop session request to {url} failed: {error}");
                    saw_transient_error = true;
                    continue;
                }
            };

            let status = response.status();
            if status.is_success() {
                let body_remaining = deadline.saturating_duration_since(Instant::now());
                if body_remaining.is_zero() {
                    log::warn!(
                        "Timed out reading desktop session response on port {port}; falling back to manual login"
                    );
                    return None;
                }

                let Ok(Ok(envelope)) =
                    tokio::time::timeout(body_remaining, response.json::<SessionEnvelope>()).await
                else {
                    saw_transient_error = true;
                    continue;
                };
                let data = envelope.data?;
                return match (data.token, data.username) {
                    (Some(token), Some(username)) if !token.is_empty() => Some((token, username)),
                    _ => None,
                };
            }

            if is_transient_session_status(status) {
                log::debug!(
                    "Transient HTTP {status} from {url} while creating desktop session; will retry"
                );
                saw_transient_error = true;
                continue;
            }

            log::info!(
                "Desktop session unavailable on port {port} (HTTP {status}); falling back to manual login"
            );
            return None;
        }

        if !saw_transient_error {
            return None;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            log::warn!(
                "Could not reach AstrBot dashboard on port {port} within {:?} to create a desktop session",
                total_timeout
            );
            return None;
        }

        tokio::time::sleep(retry_delay.min(remaining)).await;
    }
}

fn is_transient_session_status(status: StatusCode) -> bool {
    status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT
}
