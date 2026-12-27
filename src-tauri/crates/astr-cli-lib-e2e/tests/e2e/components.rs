//! Managed component auto-installation, dependency sync, and library
//! [`astr_cli_lib::progress::EventSink`] progress reporting.

use astr_cli_lib::component::{
    ComponentId, build_components_snapshot, install_component, is_component_installed,
    uninstall_component,
};
use astr_cli_lib::instance::types::InstanceState;
use astr_cli_lib::ops::{start_instance, stop_instance};

use super::support::{DaemonGuard, MockReleaseServer, TestEnv, seed_builtin_version};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deploy_auto_installs_missing_python_and_uv() {
    let server = MockReleaseServer::start();
    let env = TestEnv::build(false, false, Some(server.base_url()));
    let ctx = env.ctx();
    seed_builtin_version(&ctx.paths);
    let _daemon = DaemonGuard::start(&env).await;

    let snapshot = build_components_snapshot(&ctx.paths);
    assert!(snapshot.components.iter().all(|c| !c.installed));

    // `start_instance` runs deployment preflight, which must auto-install
    // Python 3.12 and uv from the configured GitHub proxy before creating venv.
    let started = start_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("start default");
    assert_eq!(started.state, InstanceState::Running, "{started:?}");

    let requested = server.requested_paths();
    assert!(
        requested.iter().any(|p| p.starts_with(
            "/https://api.github.com/repos/astral-sh/python-build-standalone/releases"
        )),
        "expected Python release API request, got {requested:?}"
    );
    assert!(
        requested
            .iter()
            .any(|p| p.contains("/python-build-standalone/releases/download/")),
        "expected Python archive download, got {requested:?}"
    );
    assert!(
        requested
            .iter()
            .any(|p| p.contains("/astral-sh/uv/releases/")),
        "expected uv archive download, got {requested:?}"
    );

    let expected_python =
        match astr_cli_lib::component::runtime_for_version(super::support::TEST_VERSION) {
            astr_cli_lib::component::PythonRuntime::Py310 => ComponentId::PythonCompat,
            _ => ComponentId::Python,
        };
    assert!(is_component_installed(&ctx.paths, expected_python));
    assert!(is_component_installed(&ctx.paths, ComponentId::UV));

    let events = env.sink.snapshot();
    assert!(
        events.iter().any(|e| e.kind == "download" && e.id == "uv"),
        "expected uv download progress events via EventSink, got {events:?}"
    );

    stop_instance(&ctx, "default", false, true)
        .await
        .expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requirements_only_core_installs_dependencies_with_uv() {
    let env = TestEnv::build(true, true, None);
    let ctx = env.ctx();
    seed_builtin_version(&ctx.paths);
    let _daemon = DaemonGuard::start(&env).await;

    let started = start_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("start default");
    assert_eq!(started.state, InstanceState::Running);
    stop_instance(&ctx, "default", false, true)
        .await
        .expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn component_install_and_uninstall_emit_progress_events() {
    let server = MockReleaseServer::start();
    let env = TestEnv::build(false, false, Some(server.base_url()));
    let ctx = env.ctx();

    install_component(
        &ctx.client,
        &ctx.paths,
        &ctx.config,
        ComponentId::UV,
        Some(&*env.sink),
    )
    .await
    .expect("install uv");
    assert!(is_component_installed(&ctx.paths, ComponentId::UV));
    assert!(
        env.sink.snapshot().iter().any(|e| e.id == "uv"),
        "expected download progress events for uv"
    );

    uninstall_component(&ctx.paths, ComponentId::UV).expect("uninstall uv");
    assert!(!is_component_installed(&ctx.paths, ComponentId::UV));

    install_component(
        &ctx.client,
        &ctx.paths,
        &ctx.config,
        ComponentId::UV,
        Some(&*env.sink),
    )
    .await
    .expect("reinstall uv");
    assert!(is_component_installed(&ctx.paths, ComponentId::UV));
}
