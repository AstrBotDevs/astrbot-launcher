//! `astr-cli` library: reusable, GUI-free deployment, instance, runtime,
//! backup, and daemon supervision logic.
//!
//! Both the `astr` binary (`src/cli`) and future frontends (e.g. Desktop)
//! build on this crate. The supervisor in [`daemon`] / [`supervisor`] only
//! consumes a serializable [`LaunchSpec`](runtime::LaunchSpec) and never reads
//! business configuration.

// ── Domain services ──────────────────────────────────────────────────────────
pub mod backup;
pub mod component;
pub mod dev;
pub mod download;
pub mod github;
pub mod instance;
pub mod maintenance;
pub mod ops;
pub mod runtime;
#[cfg(feature = "self-update")]
pub mod self_update;

// ── Daemon & process supervision ─────────────────────────────────────────────
pub mod daemon;
pub mod ipc;
pub mod proc;
pub mod supervisor;

// ── Shared infrastructure & primitives ───────────────────────────────────────
pub mod archive;
pub mod config;
pub mod context;
pub mod error;
pub mod fsutil;
pub mod locking;
#[cfg(feature = "launcher-import")]
pub mod migration;
pub mod network;
pub mod paths;
pub mod platform;
pub mod progress;
pub mod sync;
