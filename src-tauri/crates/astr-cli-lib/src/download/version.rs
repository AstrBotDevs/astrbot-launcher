//! AstrBot version archive download, local cache verification, and manifest registration.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::config::{AppConfig, AppManifest, InstalledVersion, resolve_version_zip_path};
use crate::error::{AppError, Result};
use crate::github::{fetch_release_by_tag, get_source_archive_urls};
use crate::locking::FileLock;
use crate::paths::Paths;
use crate::progress::EventSink;

use super::hash::{sha256_file, verify_sha256};
use super::http::{DownloadOptions, download_file_with_fallbacks, emit_download_progress};

/// A non-fatal cleanup problem: the operation itself succeeded, but some
/// on-disk residue could not be removed. Surfaced to the user instead of
/// being silently swallowed.
#[derive(Debug, Clone, Serialize)]
pub struct CleanupWarning {
    pub message: String,
}

impl CleanupWarning {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Download and register an AstrBot version archive.
pub async fn download_version(
    client: &reqwest::Client,
    paths: &Paths,
    config: &AppConfig,
    version: &str,
    sink: Option<&dyn EventSink>,
) -> Result<()> {
    log::info!("Downloading version {}", version);
    let versions_dir = paths.versions_dir();
    let zip_path = resolve_version_zip_path(paths, version)?;

    fs::create_dir_all(&versions_dir)
        .map_err(|e| AppError::io(format!("Failed to create versions dir: {e}")))?;

    if zip_path.exists()
        && let Err(e) = fs::remove_file(&zip_path)
    {
        log::warn!("Failed to remove old zip {:?}: {}", zip_path, e);
    }

    let opts = sink.map(|s| DownloadOptions {
        sink: s,
        id: version,
    });

    let core_archive_urls = get_source_archive_urls(config, version);
    let sha256 =
        download_file_with_fallbacks(client, &core_archive_urls, &zip_path, opts.as_ref(), None)
            .await?;

    finalize_version_download(sink, version, &zip_path, Some(sha256), |installed| {
        AppManifest::update(paths, move |manifest| {
            manifest
                .installed_versions
                .retain(|v| v.version != installed.version);
            manifest.installed_versions.push(installed);
            Ok(())
        })
    })
}

/// Return a verified cached version archive path, or `None` if it is missing
/// or fails its recorded SHA-256 check.
fn verified_cached_version_zip(paths: &Paths, version: &str) -> Result<Option<PathBuf>> {
    let manifest = AppManifest::load(paths)?;
    let Some(installed) = manifest
        .installed_versions
        .iter()
        .find(|v| v.version == version)
    else {
        return Ok(None);
    };
    let zip_path = resolve_version_zip_path(paths, version)?;
    if !zip_path.is_file() {
        return Ok(None);
    }

    match installed.sha256.as_deref() {
        Some(expected) => {
            if verify_sha256(&zip_path, expected, version).is_ok() {
                Ok(Some(zip_path))
            } else {
                log::warn!(
                    "Cached version archive {} failed SHA-256 verification; will re-download",
                    zip_path.display()
                );
                Ok(None)
            }
        }
        None => {
            // Archives discovered on disk (e.g. via `instance rebuild`) have no
            // recorded hash yet: compute and persist it on first verified use.
            let digest = sha256_file(&zip_path)?;
            AppManifest::update(paths, |manifest| {
                if let Some(entry) = manifest
                    .installed_versions
                    .iter_mut()
                    .find(|v| v.version == version)
                {
                    entry.sha256 = Some(digest);
                }
                Ok(())
            })?;
            Ok(Some(zip_path))
        }
    }
}

/// Ensure the version archive exists locally and is intact:
/// reuse the verified local zip when present, otherwise download what is missing.
pub async fn ensure_version_archive(
    client: &reqwest::Client,
    paths: &Paths,
    config: &AppConfig,
    version: &str,
    sink: Option<&dyn EventSink>,
) -> Result<PathBuf> {
    crate::config::validate_version_tag(version)?;
    if let Some(zip_path) = verified_cached_version_zip(paths, version)? {
        return Ok(zip_path);
    }

    // Serialize concurrent downloads of the same version across CLI processes.
    let _lock = FileLock::acquire(
        paths,
        &format!("version-{version}"),
        Duration::from_secs(120),
    )?;
    if let Some(zip_path) = verified_cached_version_zip(paths, version)? {
        return Ok(zip_path);
    }

    let release = fetch_release_by_tag(client, paths, config, version).await?;
    download_version(client, paths, config, &release.tag_name, sink).await?;
    resolve_version_zip_path(paths, version)
}

/// Discard a corrupt/unusable cached version archive, download it fresh, and
/// register its new SHA-256 digest.
pub async fn redownload_version_archive(
    client: &reqwest::Client,
    paths: &Paths,
    config: &AppConfig,
    version: &str,
    sink: Option<&dyn EventSink>,
) -> Result<PathBuf> {
    crate::config::validate_version_tag(version)?;
    let _lock = FileLock::acquire(
        paths,
        &format!("version-{version}"),
        Duration::from_secs(120),
    )?;
    let zip_path = resolve_version_zip_path(paths, version)?;
    if zip_path.exists() {
        fs::remove_file(&zip_path).map_err(|e| {
            AppError::io(format!(
                "Failed to remove corrupt version archive {}: {e}",
                zip_path.display()
            ))
        })?;
    }
    let release = fetch_release_by_tag(client, paths, config, version).await?;
    download_version(client, paths, config, &release.tag_name, sink).await?;
    resolve_version_zip_path(paths, version)
}

/// Commit point of a version download: register the archive first, and only
/// then report 100%/"done". A commit failure emits an explicit error step —
/// the archive exists on disk but is *not* registered, and the caller must
/// never see a completed download for it.
fn finalize_version_download(
    sink: Option<&dyn EventSink>,
    version: &str,
    zip_path: &Path,
    sha256: Option<String>,
    commit: impl FnOnce(InstalledVersion) -> Result<()>,
) -> Result<()> {
    let zip_path_str = zip_path
        .to_str()
        .ok_or_else(|| {
            AppError::io(format!(
                "Version zip path is not valid UTF-8: {:?}",
                zip_path
            ))
        })?
        .to_string();

    let installed = InstalledVersion {
        version: version.to_string(),
        zip_path: zip_path_str,
        sha256,
    };

    if let Err(error) = commit(installed) {
        if let Some(s) = sink {
            let size = fs::metadata(zip_path).map(|m| m.len()).ok();
            emit_download_progress(
                &DownloadOptions {
                    sink: s,
                    id: version,
                },
                size.unwrap_or(0),
                size,
                None,
                "error",
                &format!("Version registration failed: {error}"),
            );
        }
        return Err(error);
    }

    if let Some(s) = sink {
        let size = fs::metadata(zip_path).map(|m| m.len()).ok();
        emit_download_progress(
            &DownloadOptions {
                sink: s,
                id: version,
            },
            size.unwrap_or(0),
            size,
            Some(100),
            "done",
            "Download complete",
        );
    }

    Ok(())
}

/// Instances whose manifest config still points at `version` — the single
/// source of truth for "this version is in use".
pub fn version_users(paths: &Paths, version: &str) -> Result<Vec<String>> {
    Ok(AppManifest::load(paths)?
        .instances
        .iter()
        .filter(|(_, i)| i.version == version)
        .map(|(id, _)| id.clone())
        .collect())
}

/// Unregister and remove an AstrBot version archive.
///
/// Instances deployed from this version are unaffected by its removal —
/// a deployed instance owns its core/venv copy; the version entry is only
/// the cached install package. Refuses while any instance config still
/// points at the version: deleting the archive under a live pointer only
/// forces a redundant re-download on the next repair/redeploy.
pub fn remove_version(paths: &Paths, version: &str) -> Result<Vec<CleanupWarning>> {
    let users = version_users(paths, version)?;
    if !users.is_empty() {
        return Err(AppError::other(format!(
            "Version '{version}' is used by instances: {}. Point them at another version first.",
            users.join(", ")
        )));
    }
    log::info!("Removing version {}", version);
    let zip_path = resolve_version_zip_path(paths, version)?;

    AppManifest::update(paths, |manifest| {
        manifest.installed_versions.retain(|v| v.version != version);
        Ok(())
    })?;

    let mut warnings = Vec::new();
    if zip_path.exists()
        && let Err(e) = fs::remove_file(&zip_path)
    {
        log::warn!("Failed to remove zip {:?}: {}", zip_path, e);
        warnings.push(CleanupWarning::new(format!(
            "Version unregistered, but failed to delete archive {}: {e}",
            zip_path.display()
        )));
    }

    Ok(warnings)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::progress::VecEventSink;
    use crate::sync::lock_mutex_recover;

    #[test]
    fn manifest_commit_failure_yields_error_step_and_no_done_event() {
        let sink = VecEventSink::default();
        let temp = tempfile::tempdir().expect("tempdir");
        let zip_path = temp.path().join("v9.9.9.zip");
        fs::write(&zip_path, b"downloaded bytes").expect("write zip");

        let result = finalize_version_download(Some(&sink), "v9.9.9", &zip_path, None, |_| {
            Err(AppError::config("injected manifest failure"))
        });

        assert!(result.is_err(), "commit failure must fail the download");
        let events = lock_mutex_recover(&sink.events, "events");
        assert!(
            !events
                .iter()
                .any(|e| e.progress == Some(100) || e.step == "done"),
            "no 100%/done event may be emitted before the manifest commit"
        );
        let last = events.last().expect("an error event must be emitted");
        assert_eq!(last.step, "error");
        assert!(last.message.contains("injected manifest failure"));
        drop(events);

        // The archive exists on disk but was never registered.
        assert!(zip_path.exists());
    }

    #[test]
    fn done_event_is_emitted_only_after_successful_commit() {
        let sink = VecEventSink::default();
        let temp = tempfile::tempdir().expect("tempdir");
        let zip_path = temp.path().join("v1.0.0.zip");
        fs::write(&zip_path, b"downloaded bytes").expect("write zip");

        let committed = std::cell::Cell::new(false);
        finalize_version_download(Some(&sink), "v1.0.0", &zip_path, None, |installed| {
            // At commit time no terminal event may have been emitted yet.
            let events = lock_mutex_recover(&sink.events, "events");
            assert!(
                !events.iter().any(|e| e.step == "done"),
                "done must come after the commit"
            );
            drop(events);
            assert_eq!(installed.version, "v1.0.0");
            committed.set(true);
            Ok(())
        })
        .expect("finalize should succeed");

        assert!(committed.get());
        let events = lock_mutex_recover(&sink.events, "events");
        let last = events.last().expect("done event");
        assert_eq!(last.step, "done");
        assert_eq!(last.progress, Some(100));
    }
}
