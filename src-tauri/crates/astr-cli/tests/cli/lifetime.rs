//! Unix lifetime guarantees across a real daemon process boundary.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use super::support::{TEST_VERSION, TestEnv};
use astr_cli_lib::proc;

struct TestProcess {
    pid: u32,
    exe: PathBuf,
}

impl TestProcess {
    fn capture(pid: &serde_json::Value) -> Self {
        let pid = pid.as_u64().expect("test process PID") as u32;
        let exe = proc::resolve_process_executable_path(pid).expect("test executable");
        Self { pid, exe }
    }

    fn kill(&self) {
        if proc::is_expected_process_alive(self.pid, &self.exe) {
            let _ = Command::new("kill")
                .arg("-KILL")
                .arg(self.pid.to_string())
                .status();
        }
    }
}

impl Drop for TestProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

#[test]
fn daemon_crash_does_not_release_a_live_core_for_maintenance() {
    let env = TestEnv::new();
    env.run_ok(&[
        "instance",
        "create",
        "orphan",
        "--version",
        TEST_VERSION,
        "--start",
    ]);
    let core = TestProcess::capture(&env.instance_row("orphan")["pid"]);
    let daemon = TestProcess::capture(&env.status_json()["daemon"]["pid"]);
    drop(daemon); // SIGKILL only the daemon, leaving Core in its own process group.
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.status_json()["daemon"]["health"] != "offline" {
        assert!(Instant::now() < deadline, "daemon did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(TestEnv::pid_alive(core.pid));
    assert_eq!(env.instance_row("orphan")["busy"], true);
    for op in ["repair", "remove", "stop", "start", "restart"] {
        let output = env.run_raw(&["instance", op, "orphan", "--yes", "--json"]);
        assert!(
            !output.status.success(),
            "{op} accepted while Core was alive"
        );
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON error");
        assert_eq!(error["error"]["kind"], "instance_running", "{op}: {error}");
    }
    assert!(TestEnv::pid_alive(core.pid));
    // A replacement daemon has no ownership of the surviving process.
    env.run_ok(&["daemon", "start"]);
    assert_eq!(env.instance_row("orphan")["busy"], true);
    assert!(
        !env.run_raw(&["instance", "remove", "orphan", "--yes"])
            .status
            .success()
    );
    drop(core);
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.instance_row("orphan")["busy"] == true {
        assert!(Instant::now() < deadline, "Core lock not released");
        std::thread::sleep(Duration::from_millis(50));
    }
    env.run_ok(&["instance", "remove", "orphan", "--yes"]);
}

fn start_script(env: &TestEnv, script: &str) -> TestProcess {
    let dir = env.data_dir.join("instances/default/core");
    std::fs::create_dir_all(dir.join("data/dist/assets")).expect("mock dashboard directory");
    std::fs::write(dir.join("data/dist/assets/version"), TEST_VERSION)
        .expect("mock dashboard version");
    std::fs::write(dir.join("main.py"), script).expect("mock Core script");
    env.run_ok(&["instance", "start"]);
    TestProcess::capture(&env.instance_row("default")["pid"])
}

#[test]
fn stop_waits_for_the_actual_python_child_to_exit() {
    let env = TestEnv::new();
    let core = start_script(
        &env,
        r#"import signal, time
from pathlib import Path
signal.signal(signal.SIGINT, lambda *_: Path("interrupted").touch())
print("AstrBot started.", flush=True)
while not Path("release").exists():
    time.sleep(0.02)
Path("clean_exit").touch()
"#,
    );
    let dir = env.data_dir.join("instances/default/core");
    std::thread::scope(|scope| {
        let stop = scope.spawn(|| env.run_ok(&["instance", "stop"]));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.join("interrupted").exists() {
            assert!(
                Instant::now() < deadline && !stop.is_finished(),
                "SIGINT not received"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // Core has acknowledged SIGINT but cannot exit until released.
        std::thread::sleep(Duration::from_millis(250));
        assert!(!stop.is_finished(), "stop returned before child exit");
        std::fs::write(dir.join("release"), "").expect("release child");
        stop.join().expect("stop command");
    });
    assert!(dir.join("clean_exit").exists(), "child was force killed");
    assert!(!TestEnv::pid_alive(core.pid));
}

#[test]
fn monitor_and_force_stop_follow_a_child_across_exec() {
    let env = TestEnv::new();
    // Reproduce an executable change on every Unix host, independent of
    // whether its Python distribution uses an exec-based launcher.
    let core = start_script(
        &env,
        r#"import os
print("AstrBot started.", flush=True)
os.execl("/bin/sleep", "sleep", "60")
"#,
    );
    std::thread::sleep(astr_cli_lib::supervisor::MONITOR_INTERVAL + Duration::from_millis(250));
    assert_eq!(env.instance_row("default")["pid"], core.pid);
    env.run_ok(&["instance", "stop", "--force"]);
    assert!(!TestEnv::pid_alive(core.pid));
}
