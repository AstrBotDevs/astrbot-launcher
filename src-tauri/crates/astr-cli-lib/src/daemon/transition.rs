//! Durable marker for an in-flight daemon stop or restart.
//!
//! Whoever initiates a shutdown writes `run/daemon-transition.json` first and
//! removes it once the daemon's lifetime lock is free again. Clients that
//! need the daemon consult [`current`] and stay out of the way instead of
//! racing the shutdown or spawning a duplicate daemon. A marker left behind
//! by a crashed initiator goes stale after [`STALE_AFTER`] and is also
//! removed by the next daemon once it is live again.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::paths::Paths;

/// What is happening to the daemon right now.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonTransition {
    /// The daemon is being shut down with no promise of coming back.
    Stopping,
    /// The daemon is being stopped so it can be brought back (update, data
    /// directory switch): clients should wait, not spawn a replacement.
    Restarting,
}

const MARKER_FILE: &str = "daemon-transition.json";
const STALE_AFTER: Duration = Duration::from_secs(300);

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    state: DaemonTransition,
    since_millis: i64,
}

fn marker_path(paths: &Paths) -> PathBuf {
    paths.run_dir().join(MARKER_FILE)
}

/// Record that a daemon transition is beginning. Best-effort: a missing
/// marker only costs clients an "unhealthy" instead of a "transitioning".
pub(crate) fn begin(paths: &Paths, state: DaemonTransition) {
    let marker = Marker {
        state,
        since_millis: chrono::Utc::now().timestamp_millis(),
    };
    let Ok(payload) = serde_json::to_vec(&marker) else {
        return;
    };
    if let Err(e) = crate::paths::write_atomic(&marker_path(paths), &payload) {
        log::warn!("Failed to record daemon transition marker: {e}");
    }
}

/// Clear the marker now that the transition is over. Best-effort.
pub(crate) fn end(paths: &Paths) {
    let _ = fs::remove_file(marker_path(paths));
}

/// The in-flight daemon transition, if a fresh marker says so.
pub fn current(paths: &Paths) -> Option<DaemonTransition> {
    let raw = fs::read(marker_path(paths)).ok()?;
    let marker: Marker = serde_json::from_slice(&raw).ok()?;
    let age = chrono::Utc::now()
        .timestamp_millis()
        .saturating_sub(marker.since_millis);
    (age >= 0 && age <= STALE_AFTER.as_millis() as i64).then_some(marker.state)
}

/// Human-readable reason used when an operation needs the daemon while a
/// transition is in flight.
pub fn blocked_reason(paths: &Paths) -> Option<String> {
    current(paths).map(|t| match t {
        DaemonTransition::Stopping => {
            "The daemon is stopping; wait for it to finish, then retry".to_string()
        }
        DaemonTransition::Restarting => {
            "The daemon is restarting; wait for it to come back, then retry".to_string()
        }
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, Paths) {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("dirs");
        (temp, paths)
    }

    #[test]
    fn fresh_marker_reports_transition() {
        let (_temp, paths) = paths();
        assert_eq!(current(&paths), None);
        begin(&paths, DaemonTransition::Restarting);
        assert_eq!(current(&paths), Some(DaemonTransition::Restarting));
    }

    #[test]
    fn ended_marker_stops_reporting() {
        let (_temp, paths) = paths();
        begin(&paths, DaemonTransition::Stopping);
        end(&paths);
        assert_eq!(current(&paths), None);
    }

    #[test]
    fn stale_marker_is_ignored() {
        let (_temp, paths) = paths();
        let stale = Marker {
            state: DaemonTransition::Stopping,
            since_millis: chrono::Utc::now().timestamp_millis() - 3_600_000,
        };
        let payload = serde_json::to_vec(&stale).expect("marker");
        crate::paths::write_atomic(&marker_path(&paths), &payload).expect("write");
        assert_eq!(current(&paths), None);
    }

    #[test]
    fn unreadable_marker_is_ignored() {
        let (_temp, paths) = paths();
        fs::write(marker_path(&paths), b"not json").expect("write garbage");
        assert_eq!(current(&paths), None);
    }
}
