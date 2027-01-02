//! CLI-surface integration tests for the `astr` binary.
//!
//! These tests live in `astr-cli` (not `astr-cli-lib-e2e`) because they exercise clap
//! parsing, human/JSON/NDJSON rendering, and process exit codes.

#[allow(clippy::expect_used)]
mod cli_surface;
#[allow(clippy::expect_used)]
mod output;
#[allow(clippy::expect_used)]
mod support;

#[cfg(unix)]
#[allow(clippy::expect_used)]
mod lifetime;
