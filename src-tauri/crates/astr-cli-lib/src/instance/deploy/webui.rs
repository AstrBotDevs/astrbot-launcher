//! WebUI static asset preparation: download, verify version compatibility, and
//! atomically swap into `core/data/dist`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::archive::extract_zip_flat;
use crate::config::validate_instance_id;
use crate::context::AppContext;
use crate::download::{
    DownloadOptions, download_file_verified, emit_download_progress, normalize_sha256_digest,
};
use crate::error::{AppError, Result};
use crate::fsutil::{StagingDirGuard, remove_dir_all_if_exists, replace_dir};
use crate::github::fetch_release_by_tag;
use crate::network::{astrbot_dashboard_archive_urls, build_http_client_from_config};
use crate::progress::EventSink;

use super::emit_progress;

pub async fn ensure_webui_for_version(
    ctx: &AppContext,
    instance_id: &str,
    version: &str,
    sink: &dyn EventSink,
) -> Result<()> {
    ensure_webui_for_version_inner(ctx, instance_id, version, sink).await
}

pub async fn ensure_webui_for_version_after_restore(
    ctx: &AppContext,
    instance_id: &str,
    version: &str,
    sink: &dyn EventSink,
) -> Result<()> {
    ensure_webui_for_version_inner(ctx, instance_id, version, sink).await
}

async fn ensure_webui_for_version_inner(
    ctx: &AppContext,
    instance_id: &str,
    version: &str,
    sink: &dyn EventSink,
) -> Result<()> {
    validate_instance_id(instance_id)?;
    let paths = &ctx.paths;

    let core_dir = paths.instance_core_dir(instance_id);
    let data_dir = core_dir.join("data");
    let dist_dir = data_dir.join("dist");
    clear_stale_dashboard_temp_dirs(&data_dir);
    let version_file = webui_version_file(&dist_dir);
    if read_trimmed(&version_file)
        .as_deref()
        .is_some_and(|installed| versions_match(installed, version))
    {
        return Ok(());
    }

    emit_progress(sink, instance_id, "webui", "Downloading WebUI...");

    fs::create_dir_all(&data_dir)
        .map_err(|e| AppError::io(format!("Failed to create data dir: {e}")))?;
    let client = build_http_client_from_config(&ctx.config)?;
    let urls = astrbot_dashboard_archive_urls(&ctx.config, version);
    // Retain the release asset's SHA-256 digest when published on GitHub.
    let expected_sha256 = fetch_release_by_tag(&client, paths, &ctx.config, version)
        .await
        .ok()
        .and_then(|release| {
            let asset_name = format!("AstrBot-{version}-dashboard.zip");
            release
                .assets
                .into_iter()
                .find(|a| a.name == asset_name)
                .and_then(|a| a.digest)
                .and_then(|d| normalize_sha256_digest(&d))
        });
    let zip_path = data_dir.join("dashboard.zip");
    let temp_dist_dir = data_dir.join(format!(".dashboard-dist-{}", uuid::Uuid::new_v4()));
    let staging_guard = StagingDirGuard::new(temp_dist_dir.clone());
    let opts = DownloadOptions {
        sink,
        id: instance_id,
    };
    let mut last_error: Option<AppError> = None;

    for (index, url) in urls.iter().enumerate() {
        if index > 0 {
            log::warn!("Retrying WebUI download with fallback URL: {}", url);
        }

        let _ = fs::remove_file(&zip_path);
        remove_dir_all_if_exists(&temp_dist_dir)?;

        if let Err(error) = download_file_verified(
            &client,
            url,
            &zip_path,
            Some(&opts),
            expected_sha256.as_deref(),
        )
        .await
        {
            log::warn!("WebUI download failed for {}: {}", url, error);
            last_error = Some(AppError::network(format!(
                "Failed to download WebUI from {}: {}",
                url, error
            )));
            continue;
        }

        emit_progress(sink, instance_id, "webui", "Extracting WebUI...");

        match extract_webui_archive(&zip_path, &temp_dist_dir, version) {
            Ok(()) => {
                if let Err(error) = replace_dir(&temp_dist_dir, &dist_dir) {
                    last_error = Some(error);
                    break;
                }
                let size = fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0);
                emit_download_progress(
                    &opts,
                    size,
                    Some(size),
                    Some(100),
                    "done",
                    "WebUI download complete",
                );
                let _ = fs::remove_file(&zip_path);
                emit_progress(sink, instance_id, "webui", "WebUI updated");
                drop(staging_guard);
                return Ok(());
            }
            Err(error) => {
                log::warn!("WebUI archive from {} is not usable: {}", url, error);
                emit_download_progress(
                    &opts,
                    0,
                    None,
                    None,
                    "error",
                    &format!("WebUI archive validation failed: {}", error),
                );
                last_error = Some(error);
            }
        }
    }

    let _ = fs::remove_file(&zip_path);

    Err(last_error.unwrap_or_else(|| AppError::network("No usable WebUI download URL")))
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|content| content.trim().to_string())
        .filter(|content| !content.is_empty())
}

fn extract_webui_archive(zip_path: &Path, temp_dist_dir: &Path, version: &str) -> Result<()> {
    extract_zip_flat(zip_path, temp_dist_dir, None)
        .map_err(|e| AppError::io(format!("Failed to extract WebUI: {}", e.message())))?;

    let installed_version = read_trimmed(&webui_version_file(temp_dist_dir)).ok_or_else(|| {
        AppError::io(format!(
            "Downloaded WebUI archive does not contain {:?}",
            webui_version_file(temp_dist_dir)
        ))
    })?;

    if !versions_match(&installed_version, version) {
        return Err(AppError::io(format!(
            "Downloaded WebUI version {} does not match target version {}",
            installed_version, version
        )));
    }

    Ok(())
}

fn clear_stale_dashboard_temp_dirs(data_dir: &Path) {
    let entries = match fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    "Failed to read data directory {:?} before WebUI update: {}",
                    data_dir,
                    e
                );
            }
            return;
        }
    };

    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.starts_with(".dashboard-dist-") {
            let _ = remove_dir_all_if_exists(&entry.path());
        }
    }
}

fn webui_version_file(dist_dir: &Path) -> PathBuf {
    dist_dir.join("assets").join("version")
}

fn versions_match(installed: &str, target: &str) -> bool {
    installed.trim().eq_ignore_ascii_case(target.trim())
        || installed
            .trim()
            .trim_start_matches(['v', 'V'])
            .eq_ignore_ascii_case(target.trim().trim_start_matches(['v', 'V']))
}
