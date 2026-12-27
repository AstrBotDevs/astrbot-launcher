pub mod index_url;
pub mod net;
pub mod proxy;
pub mod sys_proxy;

use std::ffi::OsString;

use reqwest::Client;

use crate::config::AppConfig;
use crate::error::Result;
use crate::github::{build_api_url, build_download_url};
use index_url::{normalize_default_index, wrap_with_proxy};
use net::build_http_client_with_proxy;
use proxy::{ProxySettings, build_proxy_env_vars, resolve_proxy_from_config};

pub const MAINLAND_NPM_REGISTRY: &str = "https://registry.npmmirror.com/";
pub const MAINLAND_NODEJS_MIRROR: &str = "https://mirrors.cernet.edu.cn/nodejs-release/";
pub const MAINLAND_PYPI_MIRROR: &str = "https://mirrors.cernet.edu.cn/pypi/web/simple";
pub const MAINLAND_PYTHON_BUILD_STANDALONE_BASE: &str =
    "https://mirrors.ustc.edu.cn/github-release/astral-sh/python-build-standalone/LatestRelease/";
pub const MAINLAND_UV_RELEASE_BASE: &str =
    "https://mirrors.ustc.edu.cn/github-release/astral-sh/uv/LatestRelease/";
pub const MAINLAND_ASTRBOT_DOWNLOAD_PROXY: &str = "https://gh-proxy.org/";

pub fn mainland_acceleration(config: &AppConfig) -> bool {
    config.mainland_acceleration
}

pub fn build_http_client_from_config(config: &AppConfig) -> Result<Client> {
    build_http_client_with_proxy(proxy_settings(config)?)
}

pub fn proxy_settings(config: &AppConfig) -> Result<Option<ProxySettings>> {
    if mainland_acceleration(config) {
        // Force reqwest to ignore all proxy sources in mainland mode.
        Ok(None)
    } else {
        resolve_proxy_from_config(config)
    }
}

pub fn proxy_env_vars(config: &AppConfig) -> Result<Vec<(OsString, OsString)>> {
    if mainland_acceleration(config) {
        Ok(Vec::new())
    } else {
        build_proxy_env_vars(config)
    }
}

pub fn default_index(config: &AppConfig) -> String {
    if mainland_acceleration(config) {
        normalize_default_index(MAINLAND_PYPI_MIRROR)
    } else {
        normalize_default_index(&config.pypi_mirror)
    }
}

pub fn nodejs_mirror_root(config: &AppConfig) -> String {
    if mainland_acceleration(config) {
        MAINLAND_NODEJS_MIRROR.trim_end_matches('/').to_string()
    } else if config.nodejs_mirror.trim().is_empty() {
        "https://nodejs.org/dist".to_string()
    } else {
        config.nodejs_mirror.trim_end_matches('/').to_string()
    }
}

pub fn npm_registry(config: &AppConfig) -> Option<String> {
    if mainland_acceleration(config) {
        Some(MAINLAND_NPM_REGISTRY.to_string())
    } else {
        let trimmed = config.npm_registry.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}

pub fn astrbot_releases_api_url(config: &AppConfig) -> String {
    if mainland_acceleration(config) {
        build_api_url(MAINLAND_ASTRBOT_DOWNLOAD_PROXY)
    } else {
        build_api_url(&config.github_proxy)
    }
}

pub fn astrbot_source_archive_urls(config: &AppConfig, tag: &str) -> Vec<String> {
    let raw_url = build_download_url("", tag);
    if mainland_acceleration(config) {
        vec![
            wrap_with_proxy(MAINLAND_ASTRBOT_DOWNLOAD_PROXY, &raw_url),
            raw_url,
        ]
    } else {
        vec![build_download_url(&config.github_proxy, tag)]
    }
}

pub fn astrbot_dashboard_archive_urls(config: &AppConfig, tag: &str) -> Vec<String> {
    let tag = tag.trim();
    let registry_url =
        format!("https://astrbot-registry.soulter.top/download/astrbot-dashboard/{tag}/dist.zip");
    let github_url = format!(
        "https://github.com/AstrBotDevs/AstrBot/releases/download/{tag}/AstrBot-{tag}-dashboard.zip"
    );
    let github_fallback_url = if mainland_acceleration(config) {
        wrap_with_proxy(MAINLAND_ASTRBOT_DOWNLOAD_PROXY, &github_url)
    } else {
        wrap_with_proxy(&config.github_proxy, &github_url)
    };

    vec![registry_url, github_fallback_url]
}

pub fn build_uv_download_url(config: &AppConfig, archive_name: &str) -> String {
    if mainland_acceleration(config) {
        format!("{}{}", MAINLAND_UV_RELEASE_BASE, archive_name)
    } else {
        let raw_url = format!(
            "https://github.com/astral-sh/uv/releases/latest/download/{}",
            archive_name
        );
        wrap_with_proxy(&config.github_proxy, &raw_url)
    }
}

pub fn build_mainland_python_asset_download_url(asset_name: &str) -> String {
    format!("{}{}", MAINLAND_PYTHON_BUILD_STANDALONE_BASE, asset_name)
}

pub fn build_github_python_asset_download_url(config: &AppConfig, github_url: &str) -> String {
    wrap_with_proxy(&config.github_proxy, github_url)
}
