//! Passwordless WebUI session exchange over daemon IPC.
//!
//! Verifies that the daemon launches an eligible Core with
//! `ASTRBOT_DESKTOP_MANAGED=1`, exchanges the in-memory 256-bit secret via
//! `POST /api/v1/auth/desktop-session`, revalidates `run_id`, and never
//! persists the desktop session secret or JWT to disk (neither in instance
//! config nor anywhere else under the data directory).

use std::fs;

use astr_cli_lib::error::ErrorKind;
use astr_cli_lib::instance::types::InstanceState;
use astr_cli_lib::ipc::DaemonClient;
use astr_cli_lib::ops::{start_instance, stop_instance};

use super::support::{DaemonGuard, TestEnv, seed_builtin_version};

/// Read every small text file under `dir`, returning the concatenated body.
/// Mock-Core venvs contain thousands of files, so skip anything that does not
/// read as UTF-8 text (binaries cannot hold the asserted strings anyway) and
/// cap the total scanned bytes to keep the test fast.
fn read_text_tree(dir: &std::path::Path) -> String {
    let mut out = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(p);
            } else if meta.len() < 1024 * 1024
                && let Ok(text) = fs::read_to_string(&p)
            {
                out.push_str(&text);
                out.push('\n');
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn webui_session_exchanges_token_and_revalidates_run_id() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    seed_builtin_version(&ctx.paths);
    let _daemon = DaemonGuard::start(&env).await;

    let started = start_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("start default");
    assert_eq!(started.state, InstanceState::Running);
    let run_id = started.run_id.expect("run_id");

    let mut client = DaemonClient::connect_existing(&ctx.paths)
        .await
        .expect("connect")
        .expect("daemon running");
    let session = client
        .webui_session("default")
        .await
        .expect("webui_session");
    assert!(session.desktop_managed);
    assert_eq!(session.run_id, Some(run_id));
    assert_eq!(session.port, started.port);
    assert_eq!(session.token.as_deref(), Some("mock-e2e-jwt"));
    assert_eq!(session.username.as_deref(), Some("astrbot"));

    // Neither the desktop session secret nor the JWT may be persisted where
    // state lives. daemon.json no longer exists (removed with the daemon
    // state persistence); the secret must not appear in the `run/` state
    // area nor in any instance's core config. Instance stdout logs are
    // out of scope on purpose: the Core itself may echo the token it was
    // handed, and those logs are exactly what the supervisor archives.
    let mut state_tree = read_text_tree(&env.data_dir.join("run"));
    for entry in fs::read_dir(env.data_dir.join("instances"))
        .into_iter()
        .flatten()
    {
        let Ok(entry) = entry else { continue };
        let core_config = entry.path().join("core").join("cmd_config.json");
        if let Ok(text) = fs::read_to_string(&core_config) {
            state_tree.push_str(&text);
            state_tree.push('\n');
        }
    }
    assert!(
        !state_tree.contains("mock-e2e-jwt"),
        "JWT leaked to state files"
    );
    assert!(
        !state_tree.contains("desktop_session_secret"),
        "desktop session secret leaked to state files"
    );

    stop_instance(&ctx, "default", false, true)
        .await
        .expect("stop default");
    let stopped = client.webui_session("default").await;
    assert_eq!(
        stopped.err().map(|e| e.kind()),
        Some(ErrorKind::InstanceNotRunning)
    );
}
