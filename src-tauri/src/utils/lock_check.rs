use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::Result;
#[cfg(target_os = "windows")]
use crate::error::{AppError, ErrorKind};
#[cfg(target_os = "windows")]
use crate::process::win_api::{
    get_processes_locking_files, LockingProcessInfo, RestartManagerQueryError,
};
#[cfg(target_os = "windows")]
use walkdir::WalkDir;

/// Directory names to skip when collecting files for lock checks.
#[cfg(target_os = "windows")]
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "dist", "__pycache__"];
/// When extension whitelist mode is enabled, only files with these extensions are registered.
#[cfg(target_os = "windows")]
const EXTENSION_WHITELIST: &[&str] = &[
    "py", "js", "ts", "db", "db-shm", "db-wal", "json", "md", "html", "sh", "ps1", "bat", "cmd",
    "fish",
];

#[cfg(target_os = "windows")]
#[derive(Default)]
pub(crate) struct LockCheckFiles {
    short_paths: Vec<PathBuf>,
    long_paths: Vec<PathBuf>,
}

#[cfg(target_os = "windows")]
pub(crate) fn collect_files_for_lock_check(dir: &Path) -> Result<LockCheckFiles> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::Foundation::MAX_PATH;

    let mut files = LockCheckFiles::default();
    if !dir.exists() {
        return Ok(files);
    }

    let use_whitelist = crate::config::load_config()
        .map(|c| c.lock_check_extension_whitelist)
        .unwrap_or(false);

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
                path.extension().map(|ext| ext != "pyc").unwrap_or(true)
            };
            if !ext_match {
                continue;
            }
            if path.as_os_str().encode_wide().count() >= MAX_PATH as usize {
                files.long_paths.push(entry.into_path());
            } else {
                files.short_paths.push(entry.into_path());
            }
        }
    }

    Ok(files)
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn collect_files_for_lock_check(_dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(Vec::new())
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
        labels.push(format!("服务：{}", process.service_short_name.clone()));
    }

    if labels.is_empty() {
        format!("PID {}", process.pid)
    } else {
        format!("PID {} ({})", process.pid, labels.join(", "))
    }
}

/// Check short paths in one Restart Manager session and probe long paths exclusively.
#[cfg(target_os = "windows")]
pub(crate) fn ensure_target_not_locked(target_files: &LockCheckFiles) -> Result<()> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;

    let query = get_processes_locking_files(&target_files.short_paths);
    let mut locked_file = None;
    let mut long_path_error = None;
    for path in &target_files.long_paths {
        match OpenOptions::new().read(true).share_mode(0).open(path) {
            Ok(file) => drop(file),
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) => {
                locked_file = Some(path.as_path());
                break;
            }
            Err(e) => {
                long_path_error.get_or_insert_with(|| format!("{}：{}", path.display(), e));
            }
        }
    }

    // A confirmed lock takes precedence over a failed check on either path group.
    let locking_processes = match &query {
        Ok(processes) => processes.as_slice(),
        Err(e) => {
            log::warn!("Failed to query locking processes: {}", e);
            &[]
        }
    };
    if !locking_processes.is_empty() || locked_file.is_some() {
        return Err(locked_error(locking_processes, locked_file));
    }
    if query.is_ok() && long_path_error.is_none() {
        return Ok(());
    }

    let max_sessions = matches!(query, Err(RestartManagerQueryError::MaxSessionsReached));
    let mut detail = if max_sessions {
        "系统 Restart Manager 会话数已达上限，无法检测占用状态".to_string()
    } else {
        "目标路径占用状态检测失败".to_string()
    };
    let mut errors = Vec::new();
    if let Err(e) = query {
        let error = e.to_string();
        if !max_sessions {
            detail.push('：');
            detail.push_str(&error);
        }
        errors.push(error);
    }
    if let Some(error) = long_path_error {
        log::warn!("Failed to check long path: {}", error);
        detail.push(if max_sessions || errors.is_empty() {
            '：'
        } else {
            '；'
        });
        detail.push_str(&error);
        errors.push(error);
    }
    let mut payload = HashMap::from([
        ("detail".to_string(), detail),
        ("reason".to_string(), "check_failed".to_string()),
        ("can_continue".to_string(), "true".to_string()),
        ("query_error".to_string(), errors.join("；")),
    ]);
    if max_sessions {
        payload.insert(
            "check_failure_kind".to_string(),
            "max_sessions_reached".to_string(),
        );
    }
    Err(AppError::new(ErrorKind::ProcessLocking, payload))
}

#[cfg(target_os = "windows")]
fn locked_error(locking_processes: &[LockingProcessInfo], locked_file: Option<&Path>) -> AppError {
    let detail = match locked_file {
        Some(path) => format!("文件被占用，请关闭相关进程后重试：{}", path.display()),
        None => "目标路径被占用，请关闭相关进程后重试".to_string(),
    };
    let process_items: Vec<String> = locking_processes
        .iter()
        .map(format_locking_process)
        .collect();
    log::warn!("{} {}", detail, process_items.join("；"));
    AppError::new(
        ErrorKind::ProcessLocking,
        HashMap::from([
            ("detail".to_string(), detail),
            ("reason".to_string(), "locked".to_string()),
            ("can_continue".to_string(), "false".to_string()),
            (
                "locking_processes".to_string(),
                serde_json::to_string(&process_items).unwrap_or_else(|_| "[]".to_string()),
            ),
        ]),
    )
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn ensure_target_not_locked(_target_files: &[PathBuf]) -> Result<()> {
    Ok(())
}
