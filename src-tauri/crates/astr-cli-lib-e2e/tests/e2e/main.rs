//! Library-only end-to-end tests for `astr-cli-lib`.
//!
//! Uses the host Python interpreter staged as a managed runtime so the full
//! deployment pipeline (zip extraction, venv creation, LaunchSpec, daemon IPC,
//! supervisor, log capture, PID tracking, WebUI session exchange, and graceful
//! stop) runs offline against an in-process daemon — no `astr` CLI binary, no
//! Tauri runtime.

// Integration tests are test-only targets: `.expect()` fails fast with context.
#[allow(clippy::expect_used)]
mod backup;
#[allow(clippy::expect_used)]
mod components;
#[allow(clippy::expect_used)]
mod lifecycle;
#[allow(clippy::expect_used)]
mod migration;
#[cfg(target_os = "windows")]
#[allow(clippy::expect_used)]
mod process_lifetime;
#[allow(clippy::expect_used)]
mod self_healing;
#[allow(clippy::expect_used)]
mod support;
#[allow(clippy::expect_used)]
mod webui_session;
