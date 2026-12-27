use std::time::Duration;

use reqwest::{Client, NoProxy, Proxy};
use serde::de::DeserializeOwned;

use super::proxy::{ProxySettings, ProxySource};
use crate::error::{AppError, Result};

pub const USER_AGENT: &str = concat!(
    "astr/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/AstrBotDevs/astrbot-launcher)"
);

pub fn build_http_client_with_proxy(proxy: Option<ProxySettings>) -> Result<Client> {
    let mut builder = Client::builder().timeout(Duration::from_secs(30));

    let Some(proxy) = proxy else {
        return builder
            .no_proxy()
            .build()
            .map_err(|e| AppError::network(format!("Failed to create HTTP client: {e}")));
    };

    let mut has_proxy = false;

    if let Some(url) = proxy.all_proxy.as_deref()
        && let Some(proxy_value) = build_reqwest_proxy(Proxy::all(url), &proxy, "all")?
    {
        builder = builder.proxy(proxy_value);
        has_proxy = true;
    }

    if let Some(url) = proxy.http_proxy.as_deref()
        && let Some(proxy_value) = build_reqwest_proxy(Proxy::http(url), &proxy, "http")?
    {
        builder = builder.proxy(proxy_value);
        has_proxy = true;
    }

    if let Some(url) = proxy.https_proxy.as_deref()
        && let Some(proxy_value) = build_reqwest_proxy(Proxy::https(url), &proxy, "https")?
    {
        builder = builder.proxy(proxy_value);
        has_proxy = true;
    }

    (if has_proxy {
        builder
    } else {
        builder.no_proxy()
    })
    .build()
    .map_err(|e| AppError::network(format!("Failed to create HTTP client: {e}")))
}

fn build_reqwest_proxy(
    proxy_result: std::result::Result<Proxy, reqwest::Error>,
    settings: &ProxySettings,
    label: &str,
) -> Result<Option<Proxy>> {
    let mut reqwest_proxy = match proxy_result {
        Ok(proxy) => proxy,
        Err(error) if settings.source != ProxySource::AppConfig => {
            let source = match settings.source {
                ProxySource::AppConfig => "configured",
                ProxySource::Environment => "environment",
                ProxySource::System => "system",
            };
            log::warn!("Invalid {source} {label} proxy address, ignored: {error}");
            return Ok(None);
        }
        Err(error) => {
            return Err(AppError::config(format!("Invalid proxy address: {error}")));
        }
    };

    if let Some(no_proxy) = settings.no_proxy.as_deref() {
        reqwest_proxy = reqwest_proxy.no_proxy(NoProxy::from_string(no_proxy));
    }

    Ok(Some(reqwest_proxy))
}

/// Total timeout for large file downloads (runtime archives, release zips).
pub const DOWNLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(300);

pub async fn send_get_download(
    client: &Client,
    url: &str,
) -> std::result::Result<reqwest::Response, reqwest::Error> {
    client
        .get(url)
        .header("User-Agent", USER_AGENT)
        .timeout(DOWNLOAD_TOTAL_TIMEOUT)
        .send()
        .await
}

pub async fn send_get(
    client: &Client,
    url: &str,
    accept_json: bool,
) -> std::result::Result<reqwest::Response, reqwest::Error> {
    let request = if accept_json {
        client
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json")
    } else {
        client.get(url).header("User-Agent", USER_AGENT)
    };
    request.send().await
}

pub fn ensure_success_status(
    resp: &reqwest::Response,
    make_error: impl FnOnce(String) -> AppError,
) -> Result<()> {
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(make_error(resp.status().to_string()))
    }
}

pub async fn fetch_json<T: DeserializeOwned>(client: &Client, url: &str) -> Result<T> {
    let resp = send_get(client, url, true)
        .await
        .map_err(|e| AppError::network(format_reqwest_error(&e)))?;
    ensure_success_status(&resp, AppError::network)?;

    resp.json::<T>().await.map_err(|e| {
        AppError::network(format!(
            "Failed to parse response: {}",
            format_reqwest_error(&e)
        ))
    })
}

/// Include the underlying cause chain (DNS, TLS, connection reset, etc.) so
/// network failures are actionable instead of a bare "error sending request".
pub fn format_reqwest_error(err: &reqwest::Error) -> String {
    let mut message = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    message
}

pub async fn check_url(client: &Client, url: &str) -> Result<()> {
    let resp = send_get(client, url, false)
        .await
        .map_err(|e| AppError::network_with_url(url, e.to_string()))?;
    ensure_success_status(&resp, |detail| AppError::network_with_url(url, detail))?;
    Ok(())
}
