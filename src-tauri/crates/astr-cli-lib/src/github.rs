use std::fs;
use std::sync::{OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::error::Result;
use crate::network::index_url::wrap_with_proxy;
use crate::network::net::fetch_json;
use crate::network::{
    MAINLAND_ASTRBOT_DOWNLOAD_PROXY, astrbot_releases_api_url, astrbot_source_archive_urls,
};
use crate::paths::{Paths, write_atomic};
use crate::sync::write_lock_recover;

const ASTRBOT_REPO: &str = "AstrBotDevs/AstrBot";
const PYTHON_REPO: &str = "astral-sh/python-build-standalone";
const RELEASES_CACHE_TTL_MS: u64 = 8 * 60 * 60 * 1000;

static RELEASES_CACHE: OnceLock<RwLock<Option<ReleasesCache>>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReleasesCache {
    releases: Vec<GitHubRelease>,
    fetched_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub name: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<GitHubAsset>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// GitHub release asset digest (e.g. `"sha256:<64 hex chars>"`).
    #[serde(default)]
    pub digest: Option<String>,
}

fn releases_cache() -> &'static RwLock<Option<ReleasesCache>> {
    RELEASES_CACHE.get_or_init(|| RwLock::new(None))
}

fn now_ms() -> u64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    u64::try_from(elapsed).unwrap_or(u64::MAX)
}

fn is_cache_expired(fetched_at_ms: u64) -> bool {
    now_ms().saturating_sub(fetched_at_ms) >= RELEASES_CACHE_TTL_MS
}

fn load_releases_cache_from_disk(paths: &Paths) -> Option<ReleasesCache> {
    let path = paths.version_list_cache_file();
    if !path.exists() {
        return None;
    }

    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) => {
            log::warn!("Failed to read releases cache from {:?}: {}", path, e);
            return None;
        }
    };

    match serde_json::from_str::<ReleasesCache>(&content) {
        Ok(cache) => Some(cache),
        Err(e) => {
            log::warn!("Failed to parse releases cache from {:?}: {}", path, e);
            None
        }
    }
}

fn save_releases_cache_to_disk(paths: &Paths, cache: &ReleasesCache) {
    let path = paths.version_list_cache_file();
    let content = match serde_json::to_string_pretty(cache) {
        Ok(content) => content,
        Err(e) => {
            log::warn!("Failed to serialize releases cache: {}", e);
            return;
        }
    };

    if let Err(e) = write_atomic(&path, content.as_bytes()) {
        log::warn!("Failed to write releases cache to {:?}: {}", path, e);
    }
}

/// Build the API URL, optionally using a GitHub proxy.
/// If proxy is empty, uses the official GitHub API.
/// Proxy wraps the full original URL, e.g. `https://gh-proxy.org/https://api.github.com/...`.
pub fn build_api_url(proxy: &str) -> String {
    let raw = format!("https://api.github.com/repos/{ASTRBOT_REPO}/releases?per_page=30");
    wrap_with_proxy(proxy, &raw)
}

/// Build a raw download URL, optionally using a GitHub proxy.
pub fn build_download_url(proxy: &str, tag: &str) -> String {
    let raw = format!("https://github.com/{ASTRBOT_REPO}/archive/{tag}.zip");
    wrap_with_proxy(proxy, &raw)
}

pub async fn fetch_releases(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    force_refresh: bool,
) -> Result<Vec<GitHubRelease>> {
    let cached = {
        let mut guard = write_lock_recover(releases_cache(), "RELEASES_CACHE");
        if guard.is_none() {
            *guard = load_releases_cache_from_disk(paths);
        }
        guard.clone()
    };

    if !force_refresh
        && let Some(cache) = &cached
        && !is_cache_expired(cache.fetched_at_ms)
    {
        let age = now_ms().saturating_sub(cache.fetched_at_ms);
        log::debug!("Using cached releases (age: {}ms)", age);
        return Ok(cache.releases.clone());
    }

    let url = astrbot_releases_api_url(config);
    match fetch_json::<Vec<GitHubRelease>>(client, &url).await {
        Ok(releases) => {
            log::debug!("Fetched {} releases from GitHub", releases.len());
            let cache = ReleasesCache {
                releases: releases.clone(),
                fetched_at_ms: now_ms(),
            };
            *write_lock_recover(releases_cache(), "RELEASES_CACHE") = Some(cache.clone());
            save_releases_cache_to_disk(paths, &cache);
            Ok(releases)
        }
        Err(err) => {
            if let Some(cache) = cached {
                log::warn!(
                    "Failed to refresh releases, fallback to stale cache: {}",
                    err
                );
                return Ok(cache.releases);
            }
            Err(err)
        }
    }
}

/// Resolve a release by tag: check the cached list, then the tag API, and
/// finally fall back to the source-archive URL so a tag can still be installed
/// when the GitHub API is rate-limited or unreachable through a mirror.
pub async fn fetch_release_by_tag(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    tag: &str,
) -> Result<GitHubRelease> {
    crate::config::validate_version_tag(tag)?;
    let releases = fetch_releases(client, paths, config, false)
        .await
        .unwrap_or_default();
    if let Some(release) = releases.into_iter().find(|r| r.tag_name == tag) {
        return Ok(release);
    }

    let url = build_release_tag_api_url(config, tag);
    match fetch_json::<GitHubRelease>(client, &url).await {
        Ok(release) => Ok(release),
        Err(err) => {
            log::warn!(
                "Failed to fetch release metadata for {tag}, falling back to source archive: {err}"
            );
            Ok(GitHubRelease {
                tag_name: tag.to_string(),
                name: tag.to_string(),
                published_at: String::new(),
                prerelease: false,
                assets: Vec::new(),
                html_url: format!("https://github.com/{ASTRBOT_REPO}/tree/{tag}"),
                body: None,
            })
        }
    }
}

/// Pick the newest stable (non-prerelease, non-draft) release.
pub async fn fetch_latest_stable_release(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
) -> Result<GitHubRelease> {
    let mut releases = fetch_releases(client, paths, config, false).await?;
    releases.retain(|r| !r.prerelease);
    releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    releases
        .into_iter()
        .next()
        .ok_or_else(|| crate::error::AppError::version_not_found("latest stable release"))
}

/// Fetch python-build-standalone releases with full asset information.
pub async fn fetch_python_releases(
    client: &Client,
    config: &AppConfig,
) -> Result<Vec<GitHubRelease>> {
    let url = wrap_with_proxy(
        &config.github_proxy,
        &format!("https://api.github.com/repos/{PYTHON_REPO}/releases?per_page=10"),
    );
    fetch_json(client, &url).await
}

/// Fetch the latest uv release metadata (used to retain asset SHA-256 digests).
pub async fn fetch_uv_latest_release(client: &Client, config: &AppConfig) -> Result<GitHubRelease> {
    let url = wrap_with_proxy(
        &config.github_proxy,
        "https://api.github.com/repos/astral-sh/uv/releases/latest",
    );
    fetch_json(client, &url).await
}

/// Get the source archive URLs for a given tag, respecting mainland/proxy settings.
pub fn get_source_archive_urls(config: &AppConfig, tag: &str) -> Vec<String> {
    astrbot_source_archive_urls(config, tag)
}

/// Build a GitHub release tag API URL (useful for tests / mirrors).
pub fn build_release_tag_api_url(config: &AppConfig, tag: &str) -> String {
    let raw = format!("https://api.github.com/repos/{ASTRBOT_REPO}/releases/tags/{tag}");
    if config.mainland_acceleration {
        wrap_with_proxy(MAINLAND_ASTRBOT_DOWNLOAD_PROXY, &raw)
    } else {
        wrap_with_proxy(&config.github_proxy, &raw)
    }
}
