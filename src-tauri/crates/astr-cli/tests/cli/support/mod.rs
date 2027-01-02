//! Offline CLI test environment: a process-based `astr` runner over the
//! shared fixtures (staged host Python/uv, mock Core archives, mock release
//! server) from `astr-test-support`.

#![allow(dead_code, unused_imports)]

use std::fs;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

pub use astr_test_support::{
    MockReleaseServer, TEST_VERSION, find_host_tool, http_get_status, sha256_hex,
    stage_host_python, stage_host_uv, write_config, write_mock_version,
};

pub struct TestEnv {
    _temp: TempDir,
    pub data_dir: std::path::PathBuf,
}

impl TestEnv {
    pub fn new() -> Self {
        Self::build(true, false, None)
    }

    /// Staged Python + uv, mock GitHub proxy configured, but no local version zip.
    pub fn empty_with_proxy(github_proxy: &str) -> Self {
        let temp = tempfile::tempdir().expect("create temp dir");
        let data_dir = temp.path().join("astr-data");
        fs::create_dir_all(&data_dir).expect("create data dir");
        stage_host_python(&data_dir);
        stage_host_uv(&data_dir);
        write_config(&data_dir, Some(github_proxy));
        Self {
            _temp: temp,
            data_dir,
        }
    }

    pub fn build(
        stage_components: bool,
        with_requirements: bool,
        github_proxy: Option<&str>,
    ) -> Self {
        let temp = tempfile::tempdir().expect("create temp dir");
        let data_dir = temp.path().join("astr-data");
        fs::create_dir_all(&data_dir).expect("create data dir");

        if stage_components {
            stage_host_python(&data_dir);
            stage_host_uv(&data_dir);
        }
        write_config(&data_dir, github_proxy);
        write_mock_version(&data_dir, TEST_VERSION, with_requirements);

        let env = Self {
            _temp: temp,
            data_dir,
        };
        env.run_ok(&["instance", "rebuild", "--json"]);
        // The built-in `default` instance is auto-ensured with a lazy empty
        // version; seed it to the mock version directly (the lazy
        // first-start resolution path is covered by dedicated e2e tests).
        let manifest_path = env.data_dir.join("manifest.json");
        let raw = fs::read(&manifest_path).expect("read manifest");
        let mut manifest: Value = serde_json::from_slice(&raw).expect("manifest JSON");
        manifest["instances"]["default"]["version"] = Value::String(TEST_VERSION.to_string());
        fs::write(&manifest_path, manifest.to_string()).expect("write manifest");
        env
    }

    pub fn cmd(&self) -> Command {
        let mut cmd = Command::cargo_bin("astr").expect("locate astr binary");
        cmd.arg("--data-dir").arg(&self.data_dir);
        // Ensure CLI tests never touch a developer's real daemon or log env.
        cmd.env("ASTR_DATA_DIR", &self.data_dir);
        cmd.env_remove("RUST_LOG");
        cmd
    }

    pub fn run_raw(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = self.cmd();
        cmd.args(args);
        cmd.output().expect("run astr")
    }

    pub fn run_ok(&self, args: &[&str]) -> String {
        let out = self.run_raw(args);
        assert!(
            out.status.success(),
            "astr {:?} failed (code {:?})\nstdout: {}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf8 stdout")
    }

    pub fn run_json(&self, args: &[&str]) -> Value {
        let stdout = self.run_ok(args);
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON from {:?}: {e}\n{stdout}", args))
    }

    pub fn status_json(&self) -> Value {
        self.run_json(&["instance", "list", "--json"])
    }

    pub fn instance_row(&self, id: &str) -> Value {
        let report = self.status_json();
        report["instances"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == id))
            .unwrap_or_else(|| panic!("instance '{id}' missing from instance list: {report}"))
            .clone()
    }

    pub fn stop_all(&self) {
        let _ = self.run_raw(&["instance", "stop", "--force"]);
        let _ = self.run_raw(&["daemon", "stop"]);
    }

    pub fn pid_alive(pid: u32) -> bool {
        astr_cli_lib::proc::is_process_alive(pid)
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        self.stop_all();
        // Give Windows a moment to release file handles before TempDir cleanup.
        std::thread::sleep(Duration::from_millis(150));
    }
}
