//! `--json-stream` NDJSON event framing, terminal frames, and diagnostics.

use std::fs;

use serde_json::Value;

use super::support::{MockReleaseServer, TestEnv};

#[test]
fn json_stream_emits_ndjson_events_and_terminal_frames() {
    fn parse_frames(stdout: &[u8]) -> Vec<Value> {
        let text = std::str::from_utf8(stdout).expect("utf8 stdout");
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                serde_json::from_str(l).unwrap_or_else(|e| {
                    panic!("invalid NDJSON line: {e}\n{l}\nfull stdout:\n{text}")
                })
            })
            .collect()
    }

    fn assert_single_terminal<'a>(frames: &'a [Value], expected_type: &str) -> &'a Value {
        let terminals: Vec<&Value> = frames
            .iter()
            .filter(|f| f["type"] == "result" || f["type"] == "error")
            .collect();
        assert_eq!(
            terminals.len(),
            1,
            "stream must have exactly one terminal frame: {frames:#?}"
        );
        assert_eq!(terminals[0]["type"], expected_type, "{frames:#?}");
        assert_eq!(
            frames.last().expect("non-empty stream")["type"],
            expected_type,
            "terminal frame must be last: {frames:#?}"
        );
        &terminals[0]["data"]
    }

    // 1. Flag conflicts with `--json` and `-q`.
    let server = MockReleaseServer::start();
    let env = TestEnv::empty_with_proxy(server.base_url());
    for conflicting in [["--json", "--json-stream"], ["-q", "--json-stream"]] {
        let mut args = vec!["instance", "list"];
        args.extend(conflicting);
        let out = env.run_raw(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?} must conflict");
    }

    // 2. Errors are emitted as a terminal `error` frame on stdout, stderr stays empty.
    let err_out = env.run_raw(&["instance", "start", "nope", "--json-stream"]);
    assert_eq!(err_out.status.code(), Some(3));
    assert!(
        err_out.stderr.is_empty(),
        "--json-stream must not write diagnostics to stderr: {}",
        String::from_utf8_lossy(&err_out.stderr)
    );
    let err_frames = parse_frames(&err_out.stdout);
    let err_data = assert_single_terminal(&err_frames, "error");
    assert_eq!(err_data["kind"], "instance_not_found");

    // 3. `instance create` streams download progress and ends with a result frame.
    let created_out = env.run_raw(&["instance", "create", "bot1", "--json-stream"]);
    assert!(
        created_out.status.success(),
        "create failed: {}",
        String::from_utf8_lossy(&created_out.stdout)
    );
    assert!(created_out.stderr.is_empty());
    let created_frames = parse_frames(&created_out.stdout);
    assert!(
        created_frames.iter().any(|f| f["type"] == "progress"),
        "expected download progress frames: {created_frames:#?}"
    );
    let created_data = assert_single_terminal(&created_frames, "result");
    assert_eq!(created_data["ok"], true);
    assert_eq!(created_data["data"]["id"], "bot1");

    // 4. `instance start` streams deploy progress + daemon log lines, then a result frame.
    let start_out = env.run_raw(&["instance", "start", "bot1", "--json-stream"]);
    if !start_out.status.success() {
        let logs = env.run_raw(&["instance", "logs", "bot1", "-n", "50"]);
        panic!(
            "start failed:\n{}\n{}\ninstance logs:\n{}\n{}",
            String::from_utf8_lossy(&start_out.stdout),
            String::from_utf8_lossy(&start_out.stderr),
            String::from_utf8_lossy(&logs.stdout),
            String::from_utf8_lossy(&logs.stderr),
        );
    }
    assert!(start_out.stderr.is_empty());
    let start_frames = parse_frames(&start_out.stdout);
    assert!(
        start_frames.iter().any(|f| {
            f["type"] == "progress"
                && f["data"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("Instance started"))
        }),
        "expected deploy progress frames: {start_frames:#?}"
    );
    let start_data = assert_single_terminal(&start_frames, "result");
    assert_eq!(start_data["state"], "running");

    // 5. `instance logs` emits `log` frames (Core output captured by the daemon) followed
    //    by a terminal `result` frame.
    let logs_out = env.run_raw(&["instance", "logs", "bot1", "-n", "50", "--json-stream"]);
    assert!(logs_out.status.success());
    assert!(logs_out.stderr.is_empty());
    let log_frames = parse_frames(&logs_out.stdout);
    assert!(
        log_frames.iter().any(|f| {
            f["type"] == "log"
                && f["data"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("Mock dashboard listening"))
        }),
        "expected Core log frames: {log_frames:#?}"
    );
    assert_single_terminal(&log_frames, "result");

    // 6. `log::warn!` records become structured `diagnostic` frames on stdout.
    // The rebuild refuses while instances are busy (unified CLI/GUI guard),
    // so stop the instance first.
    env.run_ok(&["instance", "stop", "bot1", "--json-stream"]);
    fs::create_dir_all(env.data_dir.join("instances/stray-dir")).expect("create stray dir");
    let rebuild_out = env.run_raw(&["instance", "rebuild", "--json-stream"]);
    assert!(rebuild_out.status.success());
    assert!(rebuild_out.stderr.is_empty());
    let rebuild_frames = parse_frames(&rebuild_out.stdout);
    assert!(
        rebuild_frames.iter().any(|f| {
            f["type"] == "diagnostic"
                && f["data"]["level"] == "warn"
                && f["data"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("stray-dir"))
        }),
        "expected stray-dir warn diagnostic frame: {rebuild_frames:#?}"
    );
    assert_single_terminal(&rebuild_frames, "result");

    env.run_ok(&["daemon", "stop"]);
}
