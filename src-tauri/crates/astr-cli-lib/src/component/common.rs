//! Shared component installation helpers: cross-process locking, proxy/spawn
//! helpers, and verified staging-directory archive installs.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::time::Duration;

use reqwest::Client;

pub(super) use crate::archive::ArchiveFormat;
use crate::archive::extract_archive;
use crate::config::AppConfig;
use crate::download::{DownloadOptions, download_file_verified, emit_download_progress};
use crate::error::{AppError, Result};
use crate::fsutil::{StagingDirGuard, replace_dir};
use crate::locking::FileLock;
use crate::network::proxy_env_vars;
use crate::paths::Paths;
use crate::progress::{EventSink, ProgressEvent};

use super::types::ComponentId;

pub(super) fn emit_deploy_progress(
    sink: Option<&dyn EventSink>,
    id: &str,
    step: &str,
    message: &str,
) {
    if let Some(sink) = sink {
        sink.emit(ProgressEvent {
            kind: "deploy".to_string(),
            id: id.to_string(),
            step: step.to_string(),
            message: message.to_string(),
            progress: None,
            downloaded: None,
            total: None,
        });
    }
}

/// Resolve proxy environment variables, falling back to an empty list on error.
///
/// An empty list still clears inherited proxy variables on child commands so
/// mainland mode / broken proxy configs never leak host proxy settings.
pub(super) fn resolve_proxy_env_or_empty(
    config: &AppConfig,
    context: &str,
) -> Vec<(OsString, OsString)> {
    match proxy_env_vars(config) {
        Ok(vars) => vars,
        Err(e) => {
            log::warn!("Failed to prepare proxy env for {}: {}", context, e);
            Vec::new()
        }
    }
}

/// Apply `CREATE_NO_WINDOW` on Windows so console subprocesses stay hidden.
pub(super) fn suppress_console_window(cmd: &mut tokio::process::Command) {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = cmd;
}

/// Acquire the cross-process exclusive lock for a component operation.
///
/// Unlike `tokio::sync::Mutex::blocking_lock`, `FileLock` is safe to acquire
/// from synchronous functions even when called on a Tokio runtime thread, and
/// also serializes concurrent CLI / daemon processes.
pub(super) fn acquire_component_lock(paths: &Paths, id: ComponentId) -> Result<FileLock> {
    FileLock::acquire(
        paths,
        &format!("component-{}", id.as_str()),
        Duration::from_secs(600),
    )
}

pub(super) struct ArchiveInstallSpec<'a> {
    pub download_url: &'a str,
    pub target_dir: &'a Path,
    pub archive_name: &'a str,
    pub archive_format: ArchiveFormat,
    pub progress_id: &'a str,
    pub expected_sha256: Option<&'a str>,
}

/// Download and extract a component archive into a staging directory, verify
/// the staged runtime, and only then swap it into `target_dir`.
///
/// Existing installations remain untouched if download, extraction, or
/// verification fails, so partial failures never leave a half-installed runtime.
pub(super) async fn install_from_archive_with_progress<F>(
    client: &Client,
    spec: ArchiveInstallSpec<'_>,
    sink: Option<&dyn EventSink>,
    verify: F,
) -> Result<()>
where
    F: FnOnce(&Path) -> Result<()>,
{
    let ArchiveInstallSpec {
        download_url,
        target_dir,
        archive_name,
        archive_format,
        progress_id,
        expected_sha256,
    } = spec;
    let parent = target_dir
        .parent()
        .ok_or_else(|| AppError::io(format!("Target dir has no parent: {:?}", target_dir)))?;
    fs::create_dir_all(parent).map_err(|e| {
        AppError::io(format!(
            "Failed to create component parent dir {:?}: {}",
            parent, e
        ))
    })?;

    let dir_label = target_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "component".to_string());

    clear_stale_install_dirs(parent, &dir_label);

    let staging_dir = parent.join(format!(".{}.install-{}", dir_label, uuid::Uuid::new_v4()));
    fs::create_dir_all(&staging_dir).map_err(|e| {
        AppError::io(format!(
            "Failed to create staging dir {:?}: {}",
            staging_dir, e
        ))
    })?;
    let mut staging_guard = StagingDirGuard::new(staging_dir.clone());

    let opts = sink.map(|s| DownloadOptions {
        sink: s,
        id: progress_id,
    });

    let archive_path = staging_dir.join(archive_name);
    if let Err(e) = download_file_verified(
        client,
        download_url,
        &archive_path,
        opts.as_ref(),
        expected_sha256,
    )
    .await
    {
        if let Some(o) = &opts {
            emit_download_progress(
                o,
                0,
                None,
                None,
                "error",
                &format!("Download failed: {}", e),
            );
        }
        return Err(e);
    }

    if let Some(o) = &opts {
        emit_download_progress(o, 0, None, Some(99), "extracting", "Extracting");
    }

    let result = (|| -> Result<()> {
        extract_archive(&archive_path, &staging_dir, archive_format, None)?;
        if let Err(e) = fs::remove_file(&archive_path) {
            log::warn!("Failed to remove archive {:?}: {}", archive_path, e);
        }
        verify(&staging_dir)?;
        replace_dir(&staging_dir, target_dir)?;
        staging_guard.commit();
        Ok(())
    })();

    if let Err(e) = result {
        if let Some(o) = &opts {
            emit_download_progress(o, 0, None, None, "error", &format!("Install failed: {}", e));
        }
        return Err(e);
    }

    if let Some(o) = &opts {
        emit_download_progress(o, 0, None, Some(100), "done", "Install complete");
    }

    Ok(())
}

fn clear_stale_install_dirs(parent: &Path, dir_label: &str) {
    let install_prefix = format!(".{}.install-", dir_label);
    let backup_prefix = format!(".{}.backup-", dir_label);
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if (name_str.starts_with(&install_prefix) || name_str.starts_with(&backup_prefix))
            && let Err(e) = fs::remove_dir_all(entry.path())
        {
            log::warn!(
                "Failed to remove stale component staging dir {:?}: {}",
                entry.path(),
                e
            );
        }
    }
}
