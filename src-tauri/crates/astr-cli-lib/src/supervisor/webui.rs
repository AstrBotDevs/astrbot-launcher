//! Daemon-side WebUI session exchange with run-identity revalidation.

use crate::error::{AppError, Result};
use crate::instance::webui_session::{WebuiSessionInfo, fetch_desktop_session};
use crate::sync::lock_mutex_recover;

use super::Supervisor;
use super::run::RunId;
use super::transition::SlotKind;

const MAX_WEBUI_SESSION_REVALIDATION_ATTEMPTS: usize = 2;

struct SessionSnapshot {
    run_id: RunId,
    port: u16,
    secret: Option<String>,
}

impl Supervisor {
    /// Exchange the in-memory desktop session secret for a dashboard JWT.
    ///
    /// The state lock is never held across the HTTP request. If the instance
    /// restarts mid-exchange, the attempt is retried against the new run; after
    /// repeated restarts it falls back to standard (manual login) mode.
    pub async fn webui_session(&self, instance_id: &str) -> Result<WebuiSessionInfo> {
        crate::config::validate_instance_id(instance_id)?;

        for _ in 0..MAX_WEBUI_SESSION_REVALIDATION_ATTEMPTS {
            let snap = self.session_snapshot(instance_id)?;
            let run_id = snap.run_id.get();
            let Some(secret) = snap.secret else {
                return Ok(WebuiSessionInfo {
                    port: snap.port,
                    desktop_managed: false,
                    run_id: Some(run_id),
                    token: None,
                    username: None,
                });
            };

            let exchanged = fetch_desktop_session(snap.port, &secret).await;
            let current = self.session_snapshot(instance_id)?;
            if current.run_id == snap.run_id
                && current.port == snap.port
                && current.secret.is_some()
            {
                let (token, username) = exchanged.unzip();
                return Ok(WebuiSessionInfo {
                    port: snap.port,
                    desktop_managed: true,
                    run_id: Some(run_id),
                    token,
                    username,
                });
            }
            // Instance restarted or changed mode while exchanging; retry once.
        }

        let current = self.session_snapshot(instance_id)?;
        Ok(WebuiSessionInfo {
            port: current.port,
            desktop_managed: false,
            run_id: Some(current.run_id.get()),
            token: None,
            username: None,
        })
    }

    fn session_snapshot(&self, instance_id: &str) -> Result<SessionSnapshot> {
        let state = lock_mutex_recover(&self.state, "Supervisor.state");
        let entry = state
            .slots
            .get(instance_id)
            .filter(|e| e.kind == SlotKind::Live)
            .ok_or_else(|| AppError::instance_not_running(instance_id))?;
        let process = entry
            .process
            .as_ref()
            .ok_or_else(|| AppError::instance_not_running(instance_id))?;
        Ok(SessionSnapshot {
            run_id: entry.run_id,
            port: entry.port,
            secret: process.desktop_session_secret.clone(),
        })
    }
}
