//! Target file lock detection via the Windows Restart Manager.

use std::path::Path;
#[cfg(any(target_os = "windows", test))]
use std::path::PathBuf;

#[cfg(any(target_os = "windows", test))]
use walkdir::WalkDir;

use crate::config::AppConfig;
#[cfg(any(target_os = "windows", test))]
use crate::error::AppError;
use crate::error::Result;

#[cfg(target_os = "windows")]
use super::win_api::{LockingProcessInfo, RestartManagerQueryError, get_processes_locking_files};

/// Directory names to skip when collecting files for lock checks.
#[cfg(any(target_os = "windows", test))]
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "dist", "__pycache__"];
/// When extension whitelist mode is enabled, only files with these extensions are registered.
#[cfg(any(target_os = "windows", test))]
const EXTENSION_WHITELIST: &[&str] = &[
    "py", "js", "ts", "db", "db-shm", "db-wal", "json", "md", "html", "sh", "ps1", "bat", "cmd",
    "fish",
];

/// Collect files under `dir` for a single batch Restart Manager query.
///
/// Skips VCS/dependency/build/cache directories and Python bytecode files.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn collect_files_for_lock_check(
    dir: &Path,
    use_whitelist: bool,
) -> Result<Vec<PathBuf>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let mut files = Vec::new();
    let mut iter = WalkDir::new(dir).into_iter();
    while let Some(entry) = iter.next() {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        let path = entry.path();

        if entry.file_type().is_dir()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| SKIP_DIRS.contains(&name))
        {
            iter.skip_current_dir();
            continue;
        }

        if entry.file_type().is_file() {
            let ext_match = if use_whitelist {
                path.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        EXTENSION_WHITELIST
                            .iter()
                            .any(|allowed| allowed.eq_ignore_ascii_case(ext))
                    })
            } else {
                path.extension()
                    .map(|ext| !ext.eq_ignore_ascii_case("pyc"))
                    .unwrap_or(true)
            };
            if ext_match {
                files.push(entry.into_path());
            }
        }
    }

    Ok(files)
}

#[cfg(target_os = "windows")]
fn format_locking_process(process: &LockingProcessInfo) -> String {
    let mut labels = Vec::new();
    if let Some(path) = &process.executable_path {
        labels.push(path.display().to_string());
    } else if !process.app_name.is_empty() {
        labels.push(process.app_name.clone());
    }
    if !process.service_short_name.is_empty() {
        labels.push(format!("service: {}", process.service_short_name));
    }

    if labels.is_empty() {
        format!("PID {}", process.pid)
    } else {
        format!("PID {} ({})", process.pid, labels.join(", "))
    }
}

/// Ensure target files under `dir` are not locked by other processes before mutating.
///
/// Uses a single batch Windows Restart Manager query for all collected files.
/// On non-Windows platforms this is a no-op.
pub fn ensure_target_files_unlocked(dir: &Path, config: &AppConfig) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let target_files =
            collect_files_for_lock_check(dir, config.lock_check_extension_whitelist)?;
        if target_files.is_empty() {
            return Ok(());
        }

        let current_pid = std::process::id();
        let locking_processes: Vec<LockingProcessInfo> = match get_processes_locking_files(
            &target_files,
        ) {
            Ok(processes) => processes
                .into_iter()
                .filter(|p| p.pid != 0 && p.pid != current_pid)
                .collect(),
            Err(e) => {
                log::warn!("Failed to query locking processes: {e}");
                let detail = match e {
                    RestartManagerQueryError::MaxSessionsReached => {
                        "Windows Restart Manager session limit reached; unable to check file locks"
                    }
                    _ => "Failed to query target file lock status",
                };
                // `reason=check_failed` tells the GUI the check itself did
                // not run, so it may offer to continue at the user's risk.
                return Err(AppError::process_locking(format!("{detail}: {e}"))
                    .with_payload("detail", detail)
                    .with_payload("reason", "check_failed"));
            }
        };

        if locking_processes.is_empty() {
            return Ok(());
        }

        let process_items: Vec<String> = locking_processes
            .iter()
            .map(format_locking_process)
            .collect();
        let joined = process_items.join("; ");
        log::warn!("Target files are locked by: {joined}");
        Err(AppError::process_locking(format!(
            "Target path is locked by other processes: {joined}. Close them and retry."
        ))
        .with_payload("detail", "Target path is locked by other processes")
        .with_payload("reason", "locked")
        .with_payload(
            "locking_processes",
            serde_json::to_string(&process_items).unwrap_or_else(|_| "[]".to_string()),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (dir, config);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn collect_files_skips_ignored_dirs_and_pyc() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        for skipped in SKIP_DIRS {
            let dir = root.join(skipped);
            fs::create_dir_all(&dir).expect("create skipped dir");
            fs::write(dir.join("locked.py"), b"ignored").expect("write skipped file");
        }
        fs::create_dir_all(root.join("pkg")).expect("create pkg");
        fs::write(root.join("pkg/app.py"), b"print('ok')").expect("write py");
        fs::write(root.join("pkg/app.pyc"), b"bytecode").expect("write pyc");
        fs::write(root.join("pkg/config.json"), b"{}").expect("write json");
        fs::write(root.join("pkg/blob.bin"), b"\0\x01").expect("write bin");
        fs::write(root.join("README"), b"no extension").expect("write no-ext");

        let all = collect_files_for_lock_check(root, false).expect("collect all");
        assert!(all.iter().any(|p| p.ends_with("app.py")));
        assert!(all.iter().any(|p| p.ends_with("config.json")));
        assert!(all.iter().any(|p| p.ends_with("blob.bin")));
        assert!(all.iter().any(|p| p.ends_with("README")));
        assert!(!all.iter().any(|p| p.ends_with("app.pyc")));
        assert!(!all.iter().any(|p| p.ends_with("locked.py")));

        let whitelisted = collect_files_for_lock_check(root, true).expect("collect whitelist");
        assert!(whitelisted.iter().any(|p| p.ends_with("app.py")));
        assert!(whitelisted.iter().any(|p| p.ends_with("config.json")));
        assert!(!whitelisted.iter().any(|p| p.ends_with("blob.bin")));
        assert!(!whitelisted.iter().any(|p| p.ends_with("README")));
        assert!(!whitelisted.iter().any(|p| p.ends_with("locked.py")));
    }

    #[test]
    fn missing_directory_is_not_locked() {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing = temp.path().join("does-not-exist");
        let cfg = AppConfig::default();
        ensure_target_files_unlocked(&missing, &cfg).expect("missing dir is unlocked");
    }

    #[test]
    fn unlocked_directory_passes_lock_check() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("data.json"), b"{}").expect("write json");
        let cfg = AppConfig::default();
        ensure_target_files_unlocked(temp.path(), &cfg).expect("unlocked dir passes");
    }
}
