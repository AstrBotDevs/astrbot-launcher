//! OS-level process-tree lifecycle protection for `astr run`.
//!
//! Windows-only: the assertion under test is that the kill-on-close Job
//! Object cascades termination to the Core child (and its grandchild) when
//! the `astr run` parent dies abnormally — there is no Unix equivalent to
//! observe here (Unix uses process groups + `killpg` on graceful paths, and
//! the daemon/foreground graceful-shutdown behaviour is covered elsewhere).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use astr_cli_lib::context::AppContext;
use astr_cli_lib::error::ErrorKind;
use astr_cli_lib::locking::FileLock;

use super::support::{TestEnv, seed_builtin_version};

fn core_dir(env: &TestEnv, id: &str) -> PathBuf {
    env.data_dir.join("instances").join(id).join("core")
}

async fn poll_pidfile(path: &Path, deadline_secs: u64, what: &str) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(deadline_secs);
    loop {
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "{what} did not appear within {deadline_secs}s"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Assert a process dies within the bound; on timeout, best-effort kill the
/// leftover PIDs so a failed assertion cannot leak processes into the CI
/// machine, then panic.
async fn assert_dies(pid: u32, timeout: Duration, what: &str) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !astr_cli_lib::proc::is_process_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if astr_cli_lib::proc::is_process_alive(pid)
        && let Some(exe) = astr_cli_lib::proc::resolve_process_executable_path(pid)
    {
        let _ = astr_cli_lib::proc::force_kill(pid, &exe, std::slice::from_ref(&exe)).await;
    }
    panic!("{what} (PID {pid}) survived its Job Object by more than {timeout:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abnormal_foreground_parent_exit_cascades_to_core_and_grandchild() {
    let env = TestEnv::new();
    let ctx: AppContext = env.ctx();
    seed_builtin_version(&ctx.paths);

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_fake_foreground"))
        .arg("--data-dir")
        .arg(&env.data_dir)
        .arg("--instance")
        .arg("default")
        .env("ASTR_MOCK_SPAWN_CHILD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn fake_foreground");
    let parent_pid = child.id().expect("parent pid");

    let core_pid = poll_pidfile(
        &core_dir(&env, "default").join("mock_core.pid"),
        60,
        "mock_core.pid",
    )
    .await;
    let grandchild_pid = poll_pidfile(
        &core_dir(&env, "default").join("mock_grandchild.pid"),
        15,
        "mock_grandchild.pid",
    )
    .await;

    // While the run lives, its instance lock is exclusively held...
    let lock_name = "instance-default".to_string();
    let busy = FileLock::try_acquire(&ctx.paths, &lock_name);
    assert_eq!(
        busy.err().map(|e| e.kind()),
        Some(ErrorKind::InstanceBusy),
        "foreground run must hold the instance lock"
    );

    // ...and killing ONLY the `astr run` parent must not leave the Core tree
    // behind: the OS closes the parent's job handle and KILL_ON_JOB_CLOSE
    // cascades. `start_kill` targets exactly this PID — never the tree.
    child.start_kill().expect("kill parent process");
    let _status = child.wait().await.expect("reap parent");

    assert_dies(
        core_pid,
        Duration::from_secs(15),
        "Core child outlived the foreground parent",
    )
    .await;
    assert_dies(
        grandchild_pid,
        Duration::from_secs(15),
        "grandchild outlived the foreground parent",
    )
    .await;
    assert!(!astr_cli_lib::proc::is_process_alive(parent_pid));

    // The instance is usable again: the lock is re-acquirable after the
    // cascade cleanup.
    let reclaim = FileLock::try_acquire(&ctx.paths, &lock_name);
    assert!(
        reclaim.is_ok(),
        "instance lock must be re-acquirable after cascade cleanup"
    );
    drop(reclaim);
}
