use std::path::{Path, PathBuf};

use super::control::{force_kill, graceful_shutdown};
use super::identity::{
    JobGuard, build_signal_allowlist, can_signal_expected_process, is_expected_process_alive,
    resolve_process_executable_path,
};
use super::port::{check_port_available, find_available_port, find_pids_listening_on_port};
use super::spawn::configure_spawn_std;
use crate::error::ErrorKind;

#[cfg(target_os = "windows")]
use super::identity::{executable_paths_match, is_process_alive};
#[cfg(target_os = "windows")]
use super::spawn::is_windows_no_window_flag;

#[test]
#[cfg(target_os = "windows")]
fn windows_path_comparison_is_case_and_prefix_insensitive() {
    let a = Path::new(r"\\?\C:\Astr\Components\Python\py312\python.exe");
    let b = Path::new("c:/astr/components/python/py312/PYTHON.EXE");
    let c = Path::new(r"C:\astr\components\python\py310\python.exe");
    assert!(executable_paths_match(a, b));
    assert!(!executable_paths_match(a, c));
    assert_eq!(is_windows_no_window_flag(), 0x0800_0000);
}

#[test]
fn signal_allowlist_always_includes_expected_exe() {
    let expected = Path::new("/tmp/venv/bin/python");
    let extra = PathBuf::from("/tmp/runtime/bin/python3");
    let list = build_signal_allowlist(expected, std::slice::from_ref(&extra));
    assert_eq!(list.len(), 2);
    assert_eq!(list[0], expected);
    assert_eq!(list[1], extra);

    let deduped = build_signal_allowlist(expected, std::slice::from_ref(&expected.to_path_buf()));
    assert_eq!(deduped.len(), 1);
    assert!(build_signal_allowlist(Path::new(""), &[]).is_empty());
}

#[test]
fn pid_reuse_guards_reject_invalid_and_mismatched_targets() {
    let current_pid = std::process::id();
    let current_exe = std::env::current_exe().expect("current exe");

    assert!(!can_signal_expected_process(
        0,
        std::slice::from_ref(&current_exe)
    ));
    assert!(!can_signal_expected_process(
        u32::MAX,
        std::slice::from_ref(&current_exe)
    ));
    assert!(!can_signal_expected_process(current_pid, &[]));

    let bogus = PathBuf::from("/nonexistent/astr-cli-definitely-not-this-executable");
    assert!(!can_signal_expected_process(
        current_pid,
        std::slice::from_ref(&bogus)
    ));
    assert!(!is_expected_process_alive(current_pid, &bogus));

    let resolved = resolve_process_executable_path(current_pid).expect("resolve current exe");
    assert!(is_expected_process_alive(current_pid, &resolved));
    assert!(can_signal_expected_process(current_pid, &[resolved]));
}

#[tokio::test]
async fn shutdown_rejects_mismatched_executable_and_tolerates_dead_pid() {
    let current_pid = std::process::id();
    let bogus = PathBuf::from("/nonexistent/astr-cli-definitely-not-this-executable");

    let options = super::control::ShutdownOptions {
        data_root: Path::new("/nonexistent"),
        helper_exe: None,
    };
    let graceful_err = graceful_shutdown("default", current_pid, &bogus, &[], &options)
        .await
        .expect_err("must refuse to signal mismatched executable");
    assert_eq!(graceful_err.kind(), ErrorKind::Process);

    let kill_err = force_kill(current_pid, &bogus, std::slice::from_ref(&bogus))
        .await
        .expect_err("must refuse to kill mismatched executable");
    assert_eq!(kill_err.kind(), ErrorKind::Process);

    // PID 0 is never a valid live target and is treated as already exited.
    graceful_shutdown("default", 0, &bogus, &[], &options)
        .await
        .expect("dead/invalid pid is a no-op");
    force_kill(0, &bogus, &[])
        .await
        .expect("dead/invalid pid is a no-op");
}

#[tokio::test]
async fn port_availability_detects_occupied_and_invalid_host() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral");
    let port = listener.local_addr().expect("local addr").port();

    let err = check_port_available("127.0.0.1", port)
        .await
        .expect_err("occupied port must fail");
    assert_eq!(err.kind(), ErrorKind::PortOccupied);

    drop(listener);
    check_port_available("127.0.0.1", port)
        .await
        .expect("released port must be available");

    let invalid = check_port_available("definitely not a valid host name !!!", 18080)
        .await
        .expect_err("invalid host must fail");
    assert_eq!(invalid.kind(), ErrorKind::InvalidHost);
}

#[test]
fn find_available_port_binds_on_requested_host() {
    let port = find_available_port("127.0.0.1").expect("find port");
    assert!(port > 0);
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).expect("rebind port");
    drop(listener);

    let fallback_port = find_available_port("invalid host !!!").expect("fallback port");
    assert!(fallback_port > 0);
}

#[test]
fn find_pids_on_port_filters_by_allowlist() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind listener");
    let port = listener.local_addr().expect("local addr").port();
    let current_pid = std::process::id();
    let current_exe = resolve_process_executable_path(current_pid).expect("current exe");

    // Empty filter is an unfiltered read-only port query.
    assert!(find_pids_listening_on_port(port, &[]).contains(&current_pid));
    assert!(
        find_pids_listening_on_port(port, std::slice::from_ref(&current_exe))
            .contains(&current_pid)
    );

    let bogus = PathBuf::from("/nonexistent/not-the-listener");
    assert!(find_pids_listening_on_port(port, &[bogus]).is_empty());
    assert!(find_pids_listening_on_port(0, &[current_exe]).is_empty());
}

#[tokio::test]
async fn job_guard_and_spawn_configuration_work_for_child_process() {
    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = std::process::Command::new("cmd.exe");
        c.args(["/C", "ping -n 30 127.0.0.1 >NUL"]);
        c
    } else {
        let mut c = std::process::Command::new("sleep");
        c.arg("30");
        c
    };
    configure_spawn_std(&mut cmd);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let mut child = cmd.spawn().expect("spawn child");
    let pid = child.id();
    let guard = JobGuard::new().expect("job guard");
    guard.assign_child(&child).expect("assign child to job");

    let exe = resolve_process_executable_path(pid).expect("child exe");
    assert!(can_signal_expected_process(pid, std::slice::from_ref(&exe)));

    force_kill(pid, &exe, std::slice::from_ref(&exe))
        .await
        .expect("force kill child");
    let _ = child.wait();
}

/// Bounded wait for a process to disappear; returns the final aliveness so
/// failures can assert with a useful message.
#[cfg(target_os = "windows")]
async fn wait_until_dead(pid: u32, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !is_process_alive(pid) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return !is_process_alive(pid);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Spawn a long-lived `ping` child (sleeps ~30s without touching stdin), so
/// the Job Object tests have a victim that never exits on its own.
///
/// `timeout.exe` is deliberately avoided: it exits with code 1 immediately
/// when its stdin is not a console, which makes it unreliable under
/// different test hosts.
#[cfg(target_os = "windows")]
fn spawn_sleepy_child() -> std::process::Child {
    let mut cmd = std::process::Command::new("ping.exe");
    cmd.args(["-n", "30", "-w", "1000", "127.0.0.1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let child = cmd.spawn().expect("spawn ping child");
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        is_process_alive(child.id()),
        "ping.exe child died during early startup"
    );
    child
}

#[tokio::test]
#[cfg(target_os = "windows")]
async fn job_guard_keeps_child_alive_and_dropping_it_cascades() {
    // `ping` ships with Windows and sleeps without children or side ports.
    let mut child = spawn_sleepy_child();
    let pid = child.id();

    let guard = JobGuard::new().expect("job guard");
    guard.assign_child(&child).expect("assign child to job");

    // Guard alive => child keeps running.
    assert!(is_process_alive(pid));

    // Guard dropped => KILL_ON_JOB_CLOSE terminates the child, even though we
    // never signaled it ourselves.
    drop(guard);
    assert!(
        wait_until_dead(pid, std::time::Duration::from_secs(10)).await,
        "child {pid} should be cascade-killed by KILL_ON_JOB_CLOSE"
    );
    let _ = child.wait();
}

#[tokio::test]
#[cfg(target_os = "windows")]
async fn job_guards_are_isolated_between_children() {
    let mut child_a = spawn_sleepy_child();
    let mut child_b = spawn_sleepy_child();
    let pid_a = child_a.id();
    let pid_b = child_b.id();

    let guard_a = JobGuard::new().expect("job guard a");
    guard_a.assign_child(&child_a).expect("assign a");
    let guard_b = JobGuard::new().expect("job guard b");
    guard_b.assign_child(&child_b).expect("assign b");

    // Dropping guard A kills only A's child; B's job is untouched.
    drop(guard_a);
    assert!(
        wait_until_dead(pid_a, std::time::Duration::from_secs(10)).await,
        "child {pid_a} should be cascade-killed"
    );
    assert!(
        is_process_alive(pid_b),
        "child {pid_b} must survive another job's drop"
    );

    drop(guard_b);
    assert!(
        wait_until_dead(pid_b, std::time::Duration::from_secs(10)).await,
        "child {pid_b} should be cascade-killed by its own job"
    );
    let _ = child_a.wait();
    let _ = child_b.wait();
}
