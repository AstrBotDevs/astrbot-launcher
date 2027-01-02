//! Root command surface, help output, and machine-readable error contracts.

use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt as _;
use serde_json::Value;

#[test]
fn help_and_json_errors_keep_stdout_machine_readable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("fresh");
    let mut cmd = Command::cargo_bin("astr").expect("bin");
    cmd.arg("--help");
    cmd.assert()
        .success()
        .stdout(predicates::str::contains("instance").and(predicates::str::contains("run")));

    // A fresh data dir already lists the built-in `default` instance, with an
    // empty (lazy) version and no network/env initialization.
    let mut cmd = Command::cargo_bin("astr").expect("bin");
    cmd.args([
        "--data-dir".as_ref(),
        data_dir.as_os_str(),
        "instance".as_ref(),
        "list".as_ref(),
        "--json".as_ref(),
    ]);
    let out = cmd.output().expect("instance list");
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(v["daemon"]["health"], "offline");
    let instances = v["instances"].as_array().expect("array");
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0]["id"], "default");
    assert_eq!(instances[0]["version"], "");

    // Missing instance exits with 3 and emits a structured JSON error.
    let mut cmd = Command::cargo_bin("astr").expect("bin");
    cmd.args([
        "--data-dir".as_ref(),
        data_dir.as_os_str(),
        "instance".as_ref(),
        "start".as_ref(),
        "nope".as_ref(),
        "--json".as_ref(),
    ]);
    let out = cmd.output().expect("start missing");
    assert_eq!(out.status.code(), Some(3));
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid JSON error");
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["kind"], "instance_not_found");
}

#[test]
fn command_surface_disables_help_subcommand() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("fresh");
    let astr = || {
        let mut cmd = Command::cargo_bin("astr").expect("bin");
        cmd.arg("--data-dir").arg(&data_dir);
        cmd
    };

    // `-h` / `--help` remain available at the root and on nested subcommands.
    for args in [
        &["-h"][..],
        &["instance", "-h"][..],
        &["instance", "start", "-h"][..],
        &["version", "--help"][..],
        &["self-update", "--help"][..],
        &["daemon", "-h"][..],
    ] {
        let mut cmd = astr();
        cmd.args(args);
        cmd.assert()
            .success()
            .stdout(predicates::str::contains("Usage:"));
    }

    // The `help` subcommand is disabled everywhere in favor of `-h` / `--help`.
    for args in [
        &["help"][..],
        &["instance", "help"][..],
        &["version", "help"][..],
        &["component", "help"][..],
        &["config", "help"][..],
        &["backup", "help"][..],
        &["daemon", "help"][..],
    ] {
        let mut cmd = astr();
        cmd.args(args);
        cmd.assert()
            .failure()
            .code(2)
            .stderr(predicates::str::contains("unrecognized subcommand 'help'"));
    }
}

#[test]
fn only_standalone_builds_offer_self_update() {
    Command::cargo_bin("astr")
        .expect("bin")
        .args(["update", "--help"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "unrecognized subcommand 'update'",
        ));

    let temp = tempfile::tempdir().expect("tempdir");
    let mut help = Command::cargo_bin("astr").expect("bin");
    let out = help.arg("--help").output().expect("help");
    let help = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        help.lines()
            .any(|line| line.split_whitespace().next() == Some("self-update")),
        cfg!(feature = "self-update")
    );

    let mut cmd = Command::cargo_bin("astr").expect("bin");
    cmd.arg("--data-dir")
        .arg(temp.path())
        .env("ASTR_UPDATE_MANIFEST_URL", "invalid://no-network")
        .args(["self-update", "--check"]);
    let out = cmd.output().expect("check");
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).contains("Update AstrBot Launcher"),
        !cfg!(feature = "self-update")
    );
}
