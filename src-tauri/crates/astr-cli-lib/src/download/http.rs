//! Streaming HTTP downloads with progress reporting and optional SHA-256 verification.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::time::Instant;

use futures_util::StreamExt as _;
use reqwest::Client;
use sha2::{Digest as _, Sha256};

use crate::error::{AppError, Result};
use crate::network::net::{ensure_success_status, send_get_download};
use crate::progress::{EventSink, ProgressEvent};

use super::hash::{hash_mismatch_error, hex_encode};

pub struct DownloadOptions<'a> {
    pub sink: &'a dyn EventSink,
    pub id: &'a str,
}

pub fn emit_download_progress(
    opts: &DownloadOptions<'_>,
    downloaded: u64,
    total: Option<u64>,
    progress: Option<u8>,
    step: &str,
    message: &str,
) {
    opts.sink.emit(ProgressEvent {
        kind: "download".to_string(),
        id: opts.id.to_string(),
        downloaded: Some(downloaded),
        total,
        progress,
        step: step.to_string(),
        message: message.to_string(),
    });
}

fn compute_percent_0_99(downloaded: u64, total: Option<u64>) -> Option<u8> {
    let t = total?;
    if t == 0 {
        return Some(0);
    }
    let p = (downloaded.saturating_mul(99)).saturating_div(t);
    Some(u8::try_from(p.min(99)).unwrap_or(99))
}

/// Download a file, returning its lowercase hex SHA-256 and verifying it
/// against `expected_sha256` when provided.
pub async fn download_file_verified(
    client: &Client,
    url: &str,
    dest: &Path,
    opts: Option<&DownloadOptions<'_>>,
    expected_sha256: Option<&str>,
) -> Result<String> {
    log::debug!("Downloading {} -> {:?}", url, dest);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| AppError::io(e.to_string()))?;
    }

    let result = download_file_inner(client, url, dest, opts, expected_sha256).await;

    if result.is_err() {
        let _ = fs::remove_file(dest);
    }

    result
}

pub async fn download_file_with_fallbacks(
    client: &Client,
    urls: &[String],
    dest: &Path,
    opts: Option<&DownloadOptions<'_>>,
    expected_sha256: Option<&str>,
) -> Result<String> {
    let mut last_error = None;

    for (index, url) in urls.iter().enumerate() {
        if index > 0 {
            log::warn!("Retrying download with fallback URL: {}", url);
            if let Some(o) = opts {
                emit_download_progress(
                    o,
                    0,
                    None,
                    None,
                    "downloading",
                    "Primary download failed, trying fallback URL",
                );
            }
        }

        match download_file_verified(client, url, dest, opts, expected_sha256).await {
            Ok(digest) => return Ok(digest),
            Err(error) => {
                log::warn!("Download failed for {}: {}", url, error);
                last_error = Some(error);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| AppError::network("No download URLs available")))
}

async fn download_file_inner(
    client: &Client,
    url: &str,
    dest: &Path,
    opts: Option<&DownloadOptions<'_>>,
    expected_sha256: Option<&str>,
) -> Result<String> {
    let resp = send_get_download(client, url)
        .await
        .map_err(|e| AppError::network_with_url(url, e.to_string()))?;
    ensure_success_status(&resp, |status| {
        AppError::network_with_url(url, format!("HTTP {status}"))
    })?;

    let total = resp.content_length();
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();
    let mut last_percent: u8 = 0;
    let mut hasher = Sha256::new();

    if let Some(o) = opts {
        emit_download_progress(
            o,
            0,
            total,
            compute_percent_0_99(0, total),
            "downloading",
            "Starting download",
        );
    }

    let mut file = fs::File::create(dest).map_err(|e| AppError::io(e.to_string()))?;

    let mut stream = resp.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| AppError::network(e.to_string()))?;
        file.write_all(&chunk)
            .map_err(|e| AppError::io(e.to_string()))?;
        hasher.update(&chunk);

        downloaded += chunk.len() as u64;

        if let Some(o) = opts {
            let now = Instant::now();
            let current_percent = compute_percent_0_99(downloaded, total).unwrap_or(0);
            if now.duration_since(last_emit).as_millis() >= 100 || current_percent > last_percent {
                emit_download_progress(
                    o,
                    downloaded,
                    total,
                    compute_percent_0_99(downloaded, total),
                    "downloading",
                    "Downloading",
                );
                last_emit = now;
                last_percent = current_percent;
            }
        }
    }

    file.flush().map_err(|e| AppError::io(e.to_string()))?;
    let actual = hex_encode(&hasher.finalize());
    if let Some(expected) = expected_sha256
        && !actual.eq_ignore_ascii_case(expected)
    {
        return Err(hash_mismatch_error(dest, expected, &actual));
    }

    if let Some(o) = opts {
        // Keep 100 reserved for the terminal "done" event.
        emit_download_progress(
            o,
            downloaded,
            total,
            compute_percent_0_99(downloaded, total).or(Some(99)),
            "downloading",
            "Download complete",
        );
    }

    Ok(actual)
}
