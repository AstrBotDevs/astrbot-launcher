//! Desired-running instance set persisted across daemon restarts.
//!
//! `run/desired-state.json` records user intent: instances explicitly started
//! and not yet explicitly stopped. When the daemon starts with restore
//! enabled, it brings those instances back up in the background. Live runtime
//! state is never persisted — it is always probed over IPC.

use std::collections::BTreeSet;
use std::fs;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::locking::FileLock;
use crate::paths::{Paths, write_atomic};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesiredState {
    #[serde(default)]
    pub instances: BTreeSet<String>,
}

pub fn load_desired_running(paths: &Paths) -> BTreeSet<String> {
    let path = paths.desired_state_file();
    let Ok(raw) = fs::read_to_string(&path) else {
        return BTreeSet::new();
    };
    match serde_json::from_str::<DesiredState>(&raw) {
        Ok(state) => state.instances,
        Err(err) => {
            log::warn!("Failed to parse {}: {err}; ignoring", path.display());
            BTreeSet::new()
        }
    }
}

/// Persist the given set as the desired state. Callers that just performed a
/// read-modify-write under [`update_desired_running`] must use this directly;
/// other writers (the running daemon flushing its authoritative in-memory
/// set) must take the `desired-state` file lock themselves so their snapshot
/// can never interleave with a locked read-modify-write.
pub fn save_desired_running(paths: &Paths, instances: &BTreeSet<String>) -> Result<()> {
    let state = DesiredState {
        instances: instances.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&state)
        .map_err(|e| AppError::config(format!("Failed to serialize desired state: {e}")))?;
    write_atomic(&paths.desired_state_file(), &bytes)
}

/// Cross-process locked read-modify-write of the persisted desired set.
pub fn update_desired_running(
    paths: &Paths,
    f: impl FnOnce(&mut BTreeSet<String>) -> Result<()>,
) -> Result<()> {
    let _lock = FileLock::acquire(paths, "desired-state", Duration::from_secs(10))?;
    let mut current = load_desired_running(paths);
    f(&mut current)?;
    save_desired_running(paths, &current)
}

/// Drop a deleted instance from the persisted desired set (used when the
/// daemon is not running to observe the deletion).
pub fn remove_desired_instance(paths: &Paths, instance_id: &str) -> Result<()> {
    update_desired_running(paths, |desired| {
        desired.remove(instance_id);
        Ok(())
    })
}

/// Whether a daemon launched for this data directory should restore previously
/// running instances. Controlled by the GUI's `persist_instance_state` toggle
/// in `<data_dir>/desktop.json` (defaults to `true` when absent).
///
/// `desktop.json` is the single source of truth for the desktop integration
/// contract and is re-read at every daemon startup, so runtime preference
/// changes are always honored. Embedded frontends and tests can override the
/// decision explicitly via the `ASTR_DAEMON_RESTORE` environment variable
/// (`0`/`false`/`no`/`off` disables restore); the child daemon inherits it at
/// spawn time.
pub fn should_restore_instances(paths: &Paths) -> bool {
    if let Ok(raw) = std::env::var("ASTR_DAEMON_RESTORE") {
        return !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        );
    }

    #[derive(Deserialize)]
    struct RestorePref {
        #[serde(default = "default_true")]
        persist_instance_state: bool,
    }

    let Ok(raw) = fs::read_to_string(paths.root().join("desktop.json")) else {
        return true;
    };
    serde_json::from_str::<RestorePref>(&raw)
        .map(|p| p.persist_instance_state)
        .unwrap_or(true)
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use super::*;

    /// Environment mutation is process-global; serialize every test in this
    /// module so they cannot observe each other's `ASTR_DAEMON_RESTORE` value.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn env_lock() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().expect("env lock")
    }

    fn temp_paths() -> (tempfile::TempDir, Paths) {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("data");
        fs::create_dir_all(&root).expect("create data root");
        let paths = Paths::new(root).expect("paths");
        (temp, paths)
    }

    #[test]
    fn restore_defaults_to_true_when_no_pref_file() {
        let _lock = env_lock();
        // SAFETY: serialized by ENV_LOCK; no other test in this process reads
        // the variable concurrently.
        unsafe { std::env::remove_var("ASTR_DAEMON_RESTORE") };
        let (_temp, paths) = temp_paths();
        assert!(should_restore_instances(&paths));
    }

    #[test]
    fn restore_follows_desktop_json_toggle() {
        let _lock = env_lock();
        unsafe { std::env::remove_var("ASTR_DAEMON_RESTORE") };
        let (temp, paths) = temp_paths();
        std::fs::write(
            temp.path().join("data").join("desktop.json"),
            r#"{"persist_instance_state": false}"#,
        )
        .expect("write desktop.json");
        assert!(!should_restore_instances(&paths));

        std::fs::write(
            temp.path().join("data").join("desktop.json"),
            r#"{"persist_instance_state": true}"#,
        )
        .expect("write desktop.json");
        assert!(should_restore_instances(&paths));
    }

    #[test]
    fn env_override_wins_over_desktop_json() {
        let _lock = env_lock();
        let (temp, paths) = temp_paths();
        std::fs::write(
            temp.path().join("data").join("desktop.json"),
            r#"{"persist_instance_state": true}"#,
        )
        .expect("write desktop.json");

        for value in ["0", "false", "no", "off", " FALSE "] {
            // SAFETY: serialized by ENV_LOCK.
            unsafe { std::env::set_var("ASTR_DAEMON_RESTORE", value) };
            assert!(
                !should_restore_instances(&paths),
                "ASTR_DAEMON_RESTORE={value:?} must disable restore"
            );
        }

        for value in ["1", "true", "yes", "anything"] {
            // SAFETY: serialized by ENV_LOCK.
            unsafe { std::env::set_var("ASTR_DAEMON_RESTORE", value) };
            assert!(
                should_restore_instances(&paths),
                "ASTR_DAEMON_RESTORE={value:?} must enable restore"
            );
        }

        // SAFETY: serialized by ENV_LOCK.
        unsafe { std::env::remove_var("ASTR_DAEMON_RESTORE") };
    }

    #[test]
    fn remove_desired_instance_drops_only_the_deleted_id() {
        let _lock = env_lock();
        let (_temp, paths) = temp_paths();
        let mut set = BTreeSet::new();
        set.insert("inst-a".to_string());
        set.insert("inst-b".to_string());
        save_desired_running(&paths, &set).expect("save");

        remove_desired_instance(&paths, "inst-a").expect("remove");
        let remaining = load_desired_running(&paths);
        assert_eq!(
            remaining.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["inst-b"]
        );
    }
}
