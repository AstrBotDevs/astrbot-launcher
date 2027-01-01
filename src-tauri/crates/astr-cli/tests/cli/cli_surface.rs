//! Root command surface, help output, and machine-readable error contracts.

use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt as _;
use serde_json::Value;

use super::support::{TEST_VERSION, TestEnv};

#[test]
fn backup_create_identifies_the_instance_and_saved_archive() {
    let env = TestEnv::new();
    env.run_ok(&["instance", "create", "bot1", "--version", TEST_VERSION]);
    for (id, args) in [
        ("default", &["backup", "create"][..]),
        ("bot1", &["backup", "create", "bot1"][..]),
    ] {
        std::fs::create_dir_all(env.data_dir.join("instances").join(id).join("core/data"))
            .expect("create instance data");
        let stdout = env.run_ok(args);
        let prefix = format!("Created backup for instance '{id}'.\nSaved to ");
        let path = stdout
            .strip_prefix(&prefix)
            .expect("backup details")
            .trim_end();
        let archive = std::path::Path::new(path);
        assert!(archive.is_file(), "{path}");
        assert!(
            archive
                .file_name()
                .expect("filename")
                .to_string_lossy()
                .starts_with(&format!("{id}-"))
        );
    }

    assert!(env.run_ok(&["backup", "create", "-q"]).is_empty());
    for flag in ["--json", "--json-stream"] {
        let output = env.run_json(&["backup", "create", "bot1", flag]);
        let result = if flag == "--json-stream" {
            assert_eq!(output["type"], "result");
            &output["data"]
        } else {
            &output
        };
        assert_eq!(result["ok"], true);
        assert_eq!(result["action"], "backup_create");
        assert_eq!(result["data"]["instance_id"], "bot1");
        let path = result["data"]["path"].as_str().expect("backup path");
        assert!(std::path::Path::new(path).is_file(), "{path}");
    }
}

#[test]
fn help_and_json_errors_keep_stdout_machine_readable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("fresh");
    let mut cmd = Command::cargo_bin("astr").expect("bin");
    cmd.arg("--help");
    cmd.assert()
        .success()
        .stdout(predicates::str::contains("instance").and(predicates::str::contains("run")))
        .stdout(predicates::str::ends_with(
            "Documentation: https://docs.astrbot.app/en/use/astr-cli.html\n\
             GitHub: https://github.com/AstrBotDevs/AstrBot\n\n",
        ));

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
