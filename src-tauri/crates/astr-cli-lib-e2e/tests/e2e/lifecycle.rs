//! Instance CRUD, in-process daemon lifecycle, log capture, concurrent start
//! serialization, and foreground/daemon mutual exclusion.

use std::fs;
use std::time::{Duration, Instant};

use astr_cli_lib::daemon;
use astr_cli_lib::download::remove_version;
use astr_cli_lib::error::ErrorKind;
use astr_cli_lib::instance::crud::{CreateInstanceOptions, UpdateInstanceOptions};
use astr_cli_lib::instance::types::{InstanceState, RepairPreserveScope};
use astr_cli_lib::ipc::DaemonHealth;
use astr_cli_lib::ops::{
    self, create_instance, delete_instance_flow, repair_instance_flow, restart_instance,
    start_instance, stop_instance, update_instance_flow,
};
use astr_cli_lib::runtime::foreground::run_foreground;

use super::support::{DaemonGuard, TEST_VERSION, TestEnv, http_get_status, write_mock_version};

fn create_opts(id: &str, version: &str) -> CreateInstanceOptions {
    CreateInstanceOptions {
        id: Some(id.to_string()),
        name: format!("E2E {id}"),
        version: version.to_string(),
        host: "127.0.0.1".to_string(),
        port: 0,
    }
}

/// Poll until the instance's exclusive lock surfaces the foreground
/// `astr run` — the *only* registration a foreground run keeps (`busy`).
async fn wait_for_busy(ctx: &astr_cli_lib::context::AppContext, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let rows = ops::collect_status(ctx, Some(id)).await.expect("status");
        if rows[0].busy {
            return;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    panic!("foreground run did not surface as busy within 30s");
}

/// Poll until the per-instance lock is free again (busy flag cleared).
async fn wait_for_lock_free(ctx: &astr_cli_lib::context::AppContext, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let rows = ops::collect_status(ctx, Some(id)).await.expect("status");
        if !rows[0].busy {
            return;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    panic!("instance lock did not free within 30s");
}

/// The mock Core writes its own pidfile next to `core/` once the HTTP server
/// is up; foreground runs deliberately keep no launcher-side state, so tests
/// poll the pidfile from disk (deploy + venv + spawn can outlast the lock
/// acquisition by a wide margin).
async fn mock_core_pid(env: &TestEnv, id: &str) -> u32 {
    let pidfile = env
        .data_dir
        .join("instances")
        .join(id)
        .join("core")
        .join("mock_core.pid");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(raw) = fs::read_to_string(&pidfile)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "mock_core.pid did not appear within 60s for {id}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instance_create_start_update_and_remove_prune_versions() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    let _daemon = DaemonGuard::start(&env).await;
    let next_version = "v4.15.1-e2e";

    // 1. Creating an instance without starting stays stopped.
    create_instance(&ctx, create_opts("bot-a", TEST_VERSION))
        .await
        .expect("create bot-a");
    let rows = ops::collect_status(&ctx, Some("bot-a"))
        .await
        .expect("status bot-a");
    assert_eq!(rows[0].state, InstanceState::Stopped);

    // 2. Create bot-b and start it.
    create_instance(&ctx, create_opts("bot-b", TEST_VERSION))
        .await
        .expect("create bot-b");
    let started = start_instance(&ctx, "bot-b", true, &mut |_| {})
        .await
        .expect("start bot-b");
    assert_eq!(started.state, InstanceState::Running);

    // 3. Update name and switch version via the full update pipeline.
    update_instance_flow(
        &ctx,
        "bot-a",
        UpdateInstanceOptions {
            name: Some("Renamed A".to_string()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .await
    .expect("rename bot-a");
    let rows = ops::collect_status(&ctx, Some("bot-a"))
        .await
        .expect("status bot-a");
    assert_eq!(rows[0].name, "Renamed A");

    write_mock_version(&env.data_dir, next_version, false);
    astr_cli_lib::instance::rebuild::rebuild_instance_manifest_from_disk(&ctx.paths)
        .expect("rebuild manifest with next_version");
    start_instance(&ctx, "bot-a", true, &mut |_| {})
        .await
        .expect("start before upgrade");
    let updated = update_instance_flow(
        &ctx,
        "bot-a",
        UpdateInstanceOptions {
            version: Some(next_version.to_string()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .await
    .expect("switch bot-a version");
    assert_eq!(updated.from_version, TEST_VERSION);
    assert_eq!(updated.to_version, next_version);
    assert!(updated.restarted);
    assert_eq!(updated.state.state, InstanceState::Running);
    stop_instance(&ctx, "bot-a", false, true)
        .await
        .expect("stop upgraded bot");

    // 4. Archive pruning only removes versions no instance references.
    stop_instance(&ctx, "bot-b", false, true)
        .await
        .expect("stop bot-b");
    delete_instance_flow(&ctx, "bot-b")
        .await
        .expect("delete bot-b");
    let warnings = remove_version(&ctx.paths, TEST_VERSION).expect("prune TEST_VERSION");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(
        !env.data_dir
            .join("versions")
            .join(format!("{TEST_VERSION}.zip"))
            .exists(),
        "unused archive must be pruned"
    );

    // Repairing bot-a keeps its own archive intact.
    repair_instance_flow(&ctx, "bot-a", RepairPreserveScope::DataDirectory)
        .await
        .expect("repair bot-a");
    assert!(
        env.data_dir
            .join("versions")
            .join(format!("{next_version}.zip"))
            .exists(),
        "archive used by bot-a must remain"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_lifecycle_logs_restart_and_port_serving() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    // The built-in `default` instance always exists; the first start lazily
    // resolves its (empty) version to the staged mock release.
    let daemon_guard = DaemonGuard::start(&env).await;

    // 1. Start (deploys, creates venv, waits for readiness).
    let started = start_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("start default");
    assert_eq!(started.state, InstanceState::Running);
    assert_eq!(started.pid.map(TestEnv::pid_alive), Some(true));
    let pid1 = started.pid.expect("pid");
    let port = started.port;

    // Core actually serves HTTP on the assigned dashboard port.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut served = false;
    while Instant::now() < deadline {
        if let Some(resp) = http_get_status(port)
            && resp.contains("200 OK")
            && resp.contains("mock-astrbot-ok")
        {
            served = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(served, "mock Core did not serve HTTP on port {port}");

    // 2. Starting again is rejected with InstanceRunning.
    let dup = start_instance(&ctx, "default", true, &mut |_| {}).await;
    assert_eq!(
        dup.err().map(|e| e.kind()),
        Some(ErrorKind::InstanceRunning),
        "duplicate start must be rejected"
    );

    // 3. Merged status reflects daemon runtime state; health is a global
    //    resource, not a per-instance field.
    let status = ops::collect_status(&ctx, Some("default"))
        .await
        .expect("collect_status");
    let health = ops::daemon_health(&ctx.paths).await;
    assert_eq!(health.health, DaemonHealth::Healthy);
    assert!(health.pid.is_some());
    assert_eq!(status[0].state, InstanceState::Running);
    assert_eq!(status[0].pid, Some(pid1));

    // 4. Logs fetched over IPC contain the startup marker.
    let mut log_client = astr_cli_lib::ipc::DaemonClient::connect_existing(&ctx.paths)
        .await
        .expect("connect")
        .expect("daemon running");
    let mut messages = Vec::new();
    log_client
        .stream_logs("default", Some(50), false, &mut |line| {
            messages.push(line.message);
        })
        .await
        .expect("stream_logs");
    assert!(
        messages.iter().any(|m| m.contains("AstrBot started.")),
        "logs missing startup marker: {messages:?}"
    );

    // 5. Restart replaces the child PID while keeping the daemon alive.
    let restarted = restart_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("restart");
    let pid2 = restarted.pid.expect("restarted pid");
    assert_ne!(pid1, pid2, "restart must spawn a new Core process");
    assert!(!TestEnv::pid_alive(pid1), "old Core PID {pid1} must exit");

    // 6. Stop terminates Core and closes the dashboard port.
    let stopped = stop_instance(&ctx, "default", false, true)
        .await
        .expect("stop");
    assert_eq!(stopped.state, InstanceState::Stopped);
    assert!(
        !TestEnv::pid_alive(pid2),
        "stopped Core PID {pid2} must exit"
    );

    // 7. Stopping the daemon releases its file lock; health becomes the legal
    //    Offline state (not an error, no reason attached).
    daemon_guard.stop().await;
    let info = ops::daemon_health(&ctx.paths).await;
    assert_eq!(info.health, DaemonHealth::Offline);
    assert!(info.health_reason.is_none());
    let _ = daemon::stop_daemon(&ctx.paths, Duration::from_millis(100)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_restart_restores_desired_running_instances() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    for id in ["bot-a", "bot-b", "bot-c"] {
        create_instance(&ctx, create_opts(id, TEST_VERSION))
            .await
            .expect("create instance");
    }

    let daemon_guard = DaemonGuard::start(&env).await;
    let started_a = start_instance(&ctx, "bot-a", true, &mut |_| {})
        .await
        .expect("start bot-a");
    let pid_a = started_a.pid.expect("bot-a pid");
    // bot-b is explicitly started then stopped: it must NOT be restored.
    start_instance(&ctx, "bot-b", true, &mut |_| {})
        .await
        .expect("start bot-b");
    stop_instance(&ctx, "bot-b", false, true)
        .await
        .expect("stop bot-b");
    // bot-c is deleted while running: it must be pruned from desired state.
    start_instance(&ctx, "bot-c", true, &mut |_| {})
        .await
        .expect("start bot-c");
    stop_instance(&ctx, "bot-c", false, true)
        .await
        .expect("stop bot-c");
    delete_instance_flow(&ctx, "bot-c")
        .await
        .expect("delete bot-c");

    let desired = astr_cli_lib::runtime::desired::load_desired_running(&ctx.paths);
    assert_eq!(
        desired.into_iter().collect::<Vec<_>>(),
        vec!["bot-a".to_string()]
    );

    // Daemon shutdown stops managed processes but preserves desired state.
    daemon_guard.stop().await;
    assert!(
        !TestEnv::pid_alive(pid_a),
        "daemon stop must terminate bot-a"
    );
    assert_eq!(
        astr_cli_lib::runtime::desired::load_desired_running(&ctx.paths).len(),
        1
    );

    // With restore disabled, bot-a stays stopped even though desired.
    let no_restore = DaemonGuard::start_with_options(
        &env,
        daemon::DaemonServeOptions {
            restore_instances: false,
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let rows = ops::collect_status(&ctx, Some("bot-a"))
        .await
        .expect("status");
    assert_eq!(rows[0].state, InstanceState::Stopped);
    no_restore.stop().await;

    // With restore enabled, bot-a comes back automatically on daemon startup.
    let restored_guard = DaemonGuard::start(&env).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut restored_pid = None;
    while Instant::now() < deadline {
        let rows = ops::collect_status(&ctx, Some("bot-a"))
            .await
            .expect("status");
        if rows[0].state == InstanceState::Running {
            restored_pid = rows[0].pid;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let restored_pid = restored_pid.expect("bot-a was not restored within 30s");
    assert_ne!(restored_pid, pid_a);
    let bot_b = ops::collect_status(&ctx, Some("bot-b"))
        .await
        .expect("status b");
    assert_eq!(bot_b[0].state, InstanceState::Stopped);

    stop_instance(&ctx, "bot-a", false, true)
        .await
        .expect("stop bot-a");
    restored_guard.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreground_run_and_daemon_are_mutually_exclusive() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    // Built-in `default` needs no creation; the run lazily resolves its
    // version and holds the instance lock for its whole life.
    let _daemon = DaemonGuard::start(&env).await;

    let fg_ctx = env.ctx();
    let fg_task = tokio::spawn(async move { run_foreground(&fg_ctx, "default", false).await });

    wait_for_busy(&ctx, "default").await;

    // Daemon start must refuse while the foreground run holds the lock: the
    // busy probe rejects it with the unified InstanceBusy hint.
    let conflict = start_instance(&ctx, "default", true, &mut |_| {}).await;
    assert_eq!(
        conflict.err().map(|e| e.kind()),
        Some(ErrorKind::InstanceBusy),
        "daemon start must refuse while a foreground run owns the instance"
    );

    // Terminate the foreground child and verify the lock frees.
    let fg_pid = mock_core_pid(&env, "default").await;
    let fg_exe = astr_cli_lib::proc::resolve_process_executable_path(fg_pid).expect("fg exe");
    astr_cli_lib::proc::force_kill(fg_pid, &fg_exe, &[])
        .await
        .expect("force kill foreground tree");
    let _ = tokio::time::timeout(Duration::from_secs(5), fg_task).await;
    wait_for_lock_free(&ctx, "default").await;
    let status = ops::collect_status(&ctx, Some("default"))
        .await
        .expect("status after fg exit");
    assert_eq!(status[0].state, InstanceState::Stopped);

    // Now start via daemon and verify foreground refuses to double-run it.
    start_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("daemon start");
    let fg_conflict = run_foreground(&ctx, "default", true).await;
    assert_eq!(
        fg_conflict.err().map(|e| e.kind()),
        Some(ErrorKind::InstanceRunning)
    );
    stop_instance(&ctx, "default", false, true)
        .await
        .expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_starts_serialize_to_a_single_running_instance() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    // The built-in `default` instance always exists.
    let _daemon = DaemonGuard::start(&env).await;

    let mut tasks = Vec::new();
    for _ in 0..4 {
        let task_ctx = env.ctx();
        tasks.push(tokio::spawn(async move {
            start_instance(&task_ctx, "default", true, &mut |_| {}).await
        }));
    }

    let mut successes = 0;
    for task in tasks {
        let result = task.await.expect("join start task");
        match result {
            Ok(_) => successes += 1,
            Err(e) => assert!(
                matches!(
                    e.kind(),
                    ErrorKind::InstanceRunning | ErrorKind::InstanceBusy
                ),
                "unexpected error: {e}"
            ),
        }
    }
    assert_eq!(successes, 1, "exactly one concurrent start should win");

    let info = ops::daemon_health(&ctx.paths).await;
    assert_eq!(info.health, DaemonHealth::Healthy);
    assert!(info.pid.is_some());

    stop_instance(&ctx, "default", false, true)
        .await
        .expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_joins_the_daemon_restore_launch_instead_of_erroring() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    create_instance(&ctx, create_opts("bot-a", TEST_VERSION))
        .await
        .expect("create bot-a");
    let daemon_guard = DaemonGuard::start(&env).await;
    // Deploy bot-a once so the restore pass below only re-launches it.
    start_instance(&ctx, "bot-a", true, &mut |_| {})
        .await
        .expect("initial start");
    stop_instance(&ctx, "bot-a", false, true)
        .await
        .expect("stop");

    // Record intent and restart the daemon (as at app relaunch); its restore
    // pass will bring bot-a back.
    let mut desired = std::collections::BTreeSet::new();
    desired.insert("bot-a".to_string());
    astr_cli_lib::runtime::desired::save_desired_running(&ctx.paths, &desired)
        .expect("seed desired");
    daemon_guard.stop().await;

    // Hold the instance resource before the daemon starts so its restore
    // blocks on the claim, recreating the user-start-during-restore race.
    let hold = astr_cli_lib::locking::FileLock::acquire(
        &ctx.paths,
        "instance-bot-a",
        Duration::from_secs(5),
    )
    .expect("hold instance lock");
    let _daemon = DaemonGuard::start(&env).await;

    // A start racing the blocked restore used to fail instantly with
    // InstanceBusy (a spurious error: the restore launches the instance
    // anyway). It must now join the in-flight launch and return the running
    // slot.
    let joiner_ctx = env.ctx();
    let joiner =
        tokio::spawn(async move { start_instance(&joiner_ctx, "bot-a", true, &mut |_| {}).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(hold);

    let info = tokio::time::timeout(Duration::from_secs(15), joiner)
        .await
        .expect("join finishes")
        .expect("join task joins cleanly")
        .expect("start joins the restore launch instead of erroring");
    assert_eq!(info.state, InstanceState::Running);

    stop_instance(&ctx, "bot-a", false, true)
        .await
        .expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fixed_port_restart_succeeds_and_metadata_edit_keeps_process() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    let _daemon = DaemonGuard::start(&env).await;

    // Reserve a port, release it, then pin the instance to it.
    let fixed_port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind probe")
        .local_addr()
        .expect("probe addr")
        .port();

    let mut opts = create_opts("bot-fixed", TEST_VERSION);
    opts.port = fixed_port;
    create_instance(&ctx, opts).await.expect("create bot-fixed");

    let started = start_instance(&ctx, "bot-fixed", true, &mut |_| {})
        .await
        .expect("start bot-fixed");
    assert_eq!(started.state, InstanceState::Running);
    assert_eq!(
        started.port, fixed_port,
        "instance must use the pinned port"
    );
    let pid1 = started.pid.expect("pid");

    // Regression (#6): restart re-checked the port while the old process was
    // still listening, so a fixed-port restart could never succeed.
    let restarted = restart_instance(&ctx, "bot-fixed", true, &mut |_| {})
        .await
        .expect("fixed-port restart must succeed");
    let pid2 = restarted.pid.expect("restarted pid");
    assert_ne!(pid1, pid2, "restart must replace the Core process");
    assert_eq!(
        restarted.port, fixed_port,
        "restart must keep the configured fixed port"
    );
    assert!(!TestEnv::pid_alive(pid1), "old Core PID must exit");

    // Regression (#7): a pure metadata edit must not restart the process.
    let edit = update_instance_flow(
        &ctx,
        "bot-fixed",
        UpdateInstanceOptions {
            name: Some("Renamed Fixed".to_string()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .await
    .expect("metadata edit");
    assert_eq!(
        edit.plan,
        ops::InstanceUpdatePlan::MetadataOnly,
        "rename must be a metadata-only plan"
    );
    assert!(!edit.restarted, "metadata edit must not restart");
    assert_eq!(
        edit.state.pid,
        Some(pid2),
        "the running process must be untouched by a metadata edit"
    );
    let rows = ops::collect_status(&ctx, Some("bot-fixed"))
        .await
        .expect("status");
    assert_eq!(rows[0].name, "Renamed Fixed");
    assert_eq!(rows[0].state, InstanceState::Running);
    assert_eq!(rows[0].pid, Some(pid2));

    stop_instance(&ctx, "bot-fixed", false, true)
        .await
        .expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_no_wait_returns_snapshot_and_completes_detached() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    // The built-in `default` instance always exists.
    let _daemon = DaemonGuard::start(&env).await;
    let started = start_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("start default");
    let pid = started.pid.expect("pid");

    // --no-wait must return promptly (the graceful stop finishes in the
    // background) instead of blocking until the process exits.
    let begin = Instant::now();
    let snapshot = stop_instance(&ctx, "default", false, false)
        .await
        .expect("stop --no-wait");
    assert!(
        begin.elapsed() < Duration::from_secs(5),
        "no-wait stop must not block on process exit"
    );
    assert!(
        matches!(
            snapshot.state,
            InstanceState::Stopping | InstanceState::Stopped
        ),
        "snapshot must report the transition honestly: {:?}",
        snapshot.state
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline && TestEnv::pid_alive(pid) {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        !TestEnv::pid_alive(pid),
        "detached stop must terminate Core"
    );

    // The detached completion updates the slot shortly after the process
    // exits; poll until the supervisor records the final state.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut final_state = None;
    while Instant::now() < deadline {
        let rows = ops::collect_status(&ctx, Some("default"))
            .await
            .expect("status");
        final_state = Some(rows[0].state);
        if rows[0].state == InstanceState::Stopped {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert_eq!(final_state, Some(InstanceState::Stopped));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_offline_is_legal_and_instances_report_stopped() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    create_instance(&ctx, create_opts("bot-a", TEST_VERSION))
        .await
        .expect("create bot-a");

    // No daemon has ever been started: Offline is a legal state, carries no
    // "reason", and must not surface as an error anywhere.
    let health = ops::daemon_health(&ctx.paths).await;
    assert_eq!(health.health, DaemonHealth::Offline);
    assert!(
        health.health_reason.is_none(),
        "offline is not an error: {health:?}"
    );

    let rows = ops::collect_status(&ctx, Some("bot-a"))
        .await
        .expect("status without daemon");
    assert_eq!(rows[0].state, InstanceState::Stopped);
    assert!(!rows[0].busy);

    // Destructive flows are safe to proceed: the daemon is confirmed down.
    delete_instance_flow(&ctx, "bot-a")
        .await
        .expect("delete bot-a");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreground_instance_is_visible_while_daemon_is_offline() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    create_instance(&ctx, create_opts("bot-fg", TEST_VERSION))
        .await
        .expect("create bot-fg");
    // Deliberately NO daemon: the foreground run must surface through the
    // per-instance lock alone, independent of daemon health.
    let health = ops::daemon_health(&ctx.paths).await;
    assert_eq!(health.health, DaemonHealth::Offline);

    let fg_ctx = env.ctx();
    let fg_task = tokio::spawn(async move { run_foreground(&fg_ctx, "bot-fg", false).await });

    wait_for_busy(&ctx, "bot-fg").await;

    assert!(
        ops::active_instance_ids(&ctx.paths)
            .await
            .expect("daemon runs")
            .is_empty()
    );
    assert_eq!(
        ops::busy_instance_ids(&ctx).await.expect("busy instances"),
        ["bot-fg"]
    );

    // The merged status shows the unified busy signal: the instance is not
    // daemon-managed (state stays honest `Stopped`) while `busy` tells every
    // consumer the resource is held by a foreground run.
    let rows = ops::collect_status(&ctx, Some("bot-fg"))
        .await
        .expect("status");
    assert_eq!(rows[0].state, InstanceState::Stopped);
    assert!(rows[0].busy);
    assert!(
        ops::daemon_health(&ctx.paths).await.health == DaemonHealth::Offline,
        "foreground visibility must not require or start the daemon"
    );

    // Destructive flows refuse the busy instance via the lock probe,
    // regardless of daemon state. A regular (non-reserved) instance is used
    // here so the busy probe — not the built-in protection — is what refuses.
    let blocked = delete_instance_flow(&ctx, "bot-fg").await;
    assert_eq!(
        blocked.err().map(|e| e.kind()),
        Some(ErrorKind::InstanceBusy),
        "delete must refuse a running foreground instance"
    );

    let fg_pid = mock_core_pid(&env, "bot-fg").await;
    let fg_exe = astr_cli_lib::proc::resolve_process_executable_path(fg_pid).expect("fg exe");
    astr_cli_lib::proc::force_kill(fg_pid, &fg_exe, &[])
        .await
        .expect("force kill foreground tree");
    let _ = tokio::time::timeout(Duration::from_secs(5), fg_task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unhealthy_daemon_marks_instances_unknown_and_blocks_destructive_ops() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    create_instance(&ctx, create_opts("bot-a", TEST_VERSION))
        .await
        .expect("create bot-a");

    // Simulate a hung/dead daemon: something holds the daemon lock while no
    // IPC socket answers. Health must be Unhealthy WITH a concrete reason —
    // never silently "not running".
    let _hung_lock =
        astr_cli_lib::locking::FileLock::acquire(&ctx.paths, "daemon", Duration::from_secs(5))
            .expect("acquire daemon lock");

    let health = ops::daemon_health(&ctx.paths).await;
    assert_eq!(health.health, DaemonHealth::Unhealthy);
    let reason = health
        .health_reason
        .clone()
        .expect("unhealthy must keep the concrete reason");
    assert!(
        reason.contains("daemon lock"),
        "reason should explain the lock evidence: {reason}"
    );
    // The daemon cannot answer, so no pid is available — owner-metadata
    // fallbacks were deliberately removed (spec: an unreachable daemon may
    // simply lack a pid).
    assert_eq!(health.pid, None);

    // The managed instance must NOT be reported Stopped: delete/restore/clear
    // must stay closed while the true state is unverifiable.
    let rows = ops::collect_status(&ctx, Some("bot-a"))
        .await
        .expect("status");
    assert_eq!(rows[0].state, InstanceState::Unknown);

    assert_eq!(
        ops::busy_instance_ids(&ctx).await.err().map(|e| e.kind()),
        Some(ErrorKind::DaemonUnavailable)
    );
    let stopped = ops::ensure_instance_stopped(&ctx, "bot-a").await;
    assert_eq!(
        stopped.err().map(|e| e.kind()),
        Some(ErrorKind::DaemonUnavailable),
        "destructive flows must refuse to proceed on unverifiable state"
    );
    let stop = stop_instance(&ctx, "bot-a", false, true).await;
    assert_eq!(
        stop.err().map(|e| e.kind()),
        Some(ErrorKind::DaemonUnavailable),
        "stop must be honest about an unhealthy daemon"
    );
    let update = update_instance_flow(
        &ctx,
        "bot-a",
        UpdateInstanceOptions {
            name: Some("renamed".to_string()),
            ..Default::default()
        },
        &mut |_| {},
    )
    .await;
    assert_eq!(
        update.err().map(|e| e.kind()),
        Some(ErrorKind::DaemonUnavailable),
        "even a metadata edit must not run its pipeline against an unverifiable daemon"
    );

    assert_eq!(
        ops::ensure_instance_stopped(&ctx, "bot-a")
            .await
            .err()
            .map(|e| e.kind()),
        Some(ErrorKind::DaemonUnavailable)
    );
    let foreground =
        tokio::time::timeout(Duration::from_secs(6), run_foreground(&ctx, "bot-a", true))
            .await
            .expect("foreground must reject an unverifiable daemon before launch");
    assert_eq!(
        foreground.err().map(|e| e.kind()),
        Some(ErrorKind::DaemonUnavailable)
    );
    drop(_hung_lock);
    let recovered = ops::daemon_health(&ctx.paths).await;
    assert_eq!(
        recovered.health,
        DaemonHealth::Offline,
        "once the lock is released the daemon is genuinely offline again"
    );
    let rows = ops::collect_status(&ctx, Some("bot-a"))
        .await
        .expect("status");
    assert_eq!(rows[0].state, InstanceState::Stopped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn update_blocks_spawn_and_direct_serve_until_released() {
    use astr_cli_lib::locking::FileLock;
    let env = TestEnv::new();
    let ctx = env.ctx();
    let daemon = DaemonGuard::start(&env).await;
    let hold = daemon::prepare_update(&ctx.paths)
        .await
        .expect("reserve update");
    assert!(hold.was_running);
    for name in ["daemon-spawn", "daemon"] {
        assert_eq!(
            FileLock::try_acquire(&ctx.paths, name)
                .err()
                .map(|e| e.kind()),
            Some(ErrorKind::InstanceBusy)
        );
    }
    drop(hold);
    daemon.stop().await;
    let offline = daemon::prepare_update(&ctx.paths)
        .await
        .expect("reserve offline update");
    assert!(!offline.was_running);
    drop(offline);
    DaemonGuard::start(&env).await.stop().await;
}
