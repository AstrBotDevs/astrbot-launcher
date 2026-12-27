//! Passwordless WebUI sessions via AstrBot's `/api/v1/auth/desktop-session`.
//!
//! When an instance core supports AstrBot's desktop session API and its WebUI
//! assets match the core version, the supervisor starts it with
//! `ASTRBOT_DESKTOP_MANAGED=1` and a random `ASTRBOT_DESKTOP_SESSION_SECRET`.
//! Exchanging that secret over the loopback interface yields a dashboard JWT.
//! Otherwise the instance falls back to standard mode automatically.

mod eligibility;
mod exchange;

pub use eligibility::check_desktop_session_eligibility;
pub use exchange::fetch_desktop_session;

#[cfg(test)]
#[allow(clippy::expect_used)] // Tests panic on failed setup/assertions for clear diagnostics.
mod tests;

use serde::{Deserialize, Serialize};

/// The daemon exchanges the launch secret locally. Session replies contain only
/// the resulting dashboard credentials, never the launch secret. The caller
/// already knows which instance it asked about, so no id echo is carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebuiSessionInfo {
    pub port: u16,
    pub desktop_managed: bool,
    pub run_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}
