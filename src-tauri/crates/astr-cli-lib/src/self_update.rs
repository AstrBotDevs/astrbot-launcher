//! Self-update for the standalone CLI. The Launcher sidecar is built without this module.
//! Each release has its own astr.json pointing to signed, version-pinned archives.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use minisign_verify::{PublicKey, Signature};
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::error::{AppError, ErrorKind, Result};
use crate::ipc::protocol::PROTOCOL_VERSION;
use crate::locking::FileLock;
use crate::network::index_url::wrap_with_proxy;
use crate::network::net::{
    ensure_success_status, format_reqwest_error, send_get, send_get_download,
};
use crate::network::{MAINLAND_ASTRBOT_DOWNLOAD_PROXY, mainland_acceleration};
use crate::paths::Paths;
use crate::progress::{EventSink, ProgressEvent};

pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/AstrBotDevs/astrbot-launcher/releases/latest/download/astr.json";

/// Inner base64 line of the minisign public key configured in `tauri.conf.json`.
pub const DEFAULT_UPDATE_PUBKEY: &str = "RWTPGK9bSRxNXFw+hHW3/cM1xJ0CWsv60nJt6ohnD5KM+AVejjRnmksu";

const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_ARCHIVE_BYTES: usize = 256 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct CliReleaseAsset {
    pub url: String,
    pub signature: String,
    pub protocol_version: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CliReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub platforms: BTreeMap<String, CliReleaseAsset>,
}

#[derive(Debug, Clone)]
pub struct SelfUpdateOptions {
    pub current_version: String,
    pub target_exe: PathBuf,
    pub manifest_url: Option<String>,
    pub pubkey_base64: String,
    /// Only an explicit version pin allows a downgrade.
    pub requested_version: Option<String>,
}

impl SelfUpdateOptions {
    pub fn new(current_version: impl Into<String>, target_exe: PathBuf) -> Self {
        Self {
            current_version: current_version.into(),
            target_exe,
            manifest_url: None,
            pubkey_base64: DEFAULT_UPDATE_PUBKEY.to_string(),
            requested_version: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SelfUpdatePlan {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub target_exe: PathBuf,
    asset: Option<CliReleaseAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelfUpdateResult {
    pub previous_version: String,
    pub latest_version: String,
    pub current_version: String,
    pub update_available: bool,
    pub updated: bool,
    pub binary_path: PathBuf,
    pub daemon_was_running: bool,
    pub daemon_restarted: bool,
}

pub fn platform_key_for(os: &str, arch: &str) -> Result<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Ok("cli-darwin-aarch64"),
        ("macos", "x86_64") => Ok("cli-darwin-x86_64"),
        ("linux", "x86_64") => Ok("cli-linux-x86_64"),
        ("linux", "aarch64") => Ok("cli-linux-aarch64"),
        ("windows", "x86_64") => Ok("cli-windows-x86_64"),
        ("windows", "aarch64") => Ok("cli-windows-aarch64"),
        _ => Err(AppError::other(format!(
            "Self-update is not supported on {os}-{arch}"
        ))),
    }
}

pub fn cli_platform_key() -> Result<&'static str> {
    platform_key_for(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn manifest_url_for_version(version: &str) -> String {
    let tag = version.trim().trim_start_matches('v');
    format!("https://github.com/AstrBotDevs/astrbot-launcher/releases/download/v{tag}/astr.json")
}

fn normalize_version(version: &str) -> &str {
    version.trim().trim_start_matches('v')
}

fn parse_version(raw: &str) -> Result<semver::Version> {
    semver::Version::parse(normalize_version(raw))
        .map_err(|e| AppError::other(format!("Invalid CLI version {raw:?}: {e}")))
}

fn is_inside_app_bundle(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().to_string_lossy().ends_with(".app"))
}

fn expected_binary_name() -> &'static str {
    if cfg!(windows) { "astr.exe" } else { "astr" }
}

fn url_candidates(config: &AppConfig, raw_url: &str) -> Vec<String> {
    if mainland_acceleration(config) {
        vec![
            wrap_with_proxy(MAINLAND_ASTRBOT_DOWNLOAD_PROXY, raw_url),
            raw_url.to_string(),
        ]
    } else {
        vec![wrap_with_proxy(&config.github_proxy, raw_url)]
    }
}

async fn fetch_manifest(
    client: &Client,
    config: &AppConfig,
    raw_url: &str,
) -> Result<CliReleaseManifest> {
    let mut last_err = None;
    for url in url_candidates(config, raw_url) {
        let response = send_get(client, &url, true).await;
        match read_limited(response, &url, MAX_MANIFEST_BYTES)
            .await
            .and_then(|bytes| {
                serde_json::from_slice(&bytes)
                    .map_err(|e| AppError::network(format!("Invalid astr.json: {e}")))
            }) {
            Ok(manifest) => return Ok(manifest),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| AppError::network("Failed to fetch update manifest")))
}

pub async fn plan_self_update(
    client: &Client,
    config: &AppConfig,
    options: &SelfUpdateOptions,
) -> Result<SelfUpdatePlan> {
    if is_inside_app_bundle(&options.target_exe) {
        return Err(AppError::other(format!(
            "{} is inside an application bundle and is managed by the desktop app; update AstrBot Launcher instead",
            options.target_exe.display()
        )));
    }

    let requested = options
        .requested_version
        .as_deref()
        .map(parse_version)
        .transpose()?;
    let raw_url = options
        .manifest_url
        .as_deref()
        .unwrap_or(DEFAULT_MANIFEST_URL);
    let manifest = fetch_manifest(client, config, raw_url).await?;
    let current = parse_version(&options.current_version)?;
    let latest = parse_version(&manifest.version)?;
    if let Some(pin) = &requested
        && pin != &latest
    {
        return Err(AppError::other(format!(
            "Requested astr {pin}, but the manifest describes {latest}"
        )));
    }
    let update_available = latest > current || (requested.is_some() && latest != current);
    let current_version = current.to_string();
    let latest_version = latest.to_string();

    if !update_available {
        return Ok(SelfUpdatePlan {
            current_version,
            latest_version,
            update_available: false,
            target_exe: options.target_exe.clone(),
            asset: None,
        });
    }

    let key = cli_platform_key()?;
    let asset = manifest.platforms.get(key).cloned().ok_or_else(|| {
        AppError::other(format!(
            "Release {} does not contain a CLI package for {key}",
            manifest.version
        ))
    })?;

    let remote_protocol = asset.protocol_version;
    if remote_protocol != PROTOCOL_VERSION {
        return Err(AppError::new(
            ErrorKind::ProtocolMismatch,
            format!(
                "Release {} uses daemon IPC protocol {remote_protocol}, but this build expects {PROTOCOL_VERSION}. Upgrade the CLI and any Launcher sharing this data directory together using the release packages.",
                manifest.version
            ),
        ));
    }

    Ok(SelfUpdatePlan {
        current_version,
        latest_version,
        update_available: true,
        target_exe: options.target_exe.clone(),
        asset: Some(asset),
    })
}

pub async fn apply_self_update(
    client: &Client,
    config: &AppConfig,
    paths: &Paths,
    sink: &dyn EventSink,
    options: &SelfUpdateOptions,
    plan: &SelfUpdatePlan,
) -> Result<SelfUpdateResult> {
    let mut result = SelfUpdateResult {
        previous_version: plan.current_version.clone(),
        latest_version: plan.latest_version.clone(),
        current_version: plan.current_version.clone(),
        update_available: plan.update_available,
        updated: false,
        binary_path: plan.target_exe.clone(),
        daemon_was_running: false,
        daemon_restarted: false,
    };
    if !plan.update_available {
        return Ok(result);
    }
    let asset = plan.asset.as_ref().ok_or_else(|| {
        AppError::other("Self-update plan is marked updatable but has no release asset")
    })?;

    emit_step(
        sink,
        "download",
        format!("Downloading astr {}...", plan.latest_version),
    );
    let archive_bytes =
        download_and_verify_archive(client, config, asset, &options.pubkey_base64).await?;

    emit_step(sink, "verify", "Extracting and checking update package...");
    let binary_bytes = extract_astr_binary(&archive_bytes, expected_binary_name())?;
    // The daemon may belong to the GUI or another CLI. Never stop it or change
    // its transition marker just to replace our own executable.
    let _update = lock_installation(&plan.target_exe)?;
    if !has_version(&plan.target_exe, &plan.current_version).await {
        return Err(AppError::other(
            "The installed astr changed or cannot be verified. Run `astr self-update` again.",
        ));
    }
    result.daemon_was_running = FileLock::is_held(paths, "daemon")?;
    let staged_path = stage_binary(&plan.target_exe, &binary_bytes, &plan.latest_version).await?;

    emit_step(
        sink,
        "install",
        format!("Installing astr {}...", plan.latest_version),
    );
    if let Err(error) = replace_binary(&plan.target_exe, &staged_path) {
        let _ = fs::remove_file(&staged_path);
        return Err(error);
    }
    result.updated = true;
    result.current_version = plan.latest_version.clone();

    Ok(result)
}

fn emit_step(sink: &dyn EventSink, step: &str, message: impl Into<String>) {
    sink.emit(ProgressEvent {
        kind: "download".to_string(),
        id: "self-update".to_string(),
        step: step.to_string(),
        message: message.into(),
        progress: None,
        downloaded: None,
        total: None,
    });
}

async fn download_and_verify_archive(
    client: &Client,
    config: &AppConfig,
    asset: &CliReleaseAsset,
    pubkey_base64: &str,
) -> Result<Vec<u8>> {
    let mut last_err = None;
    for url in url_candidates(config, &asset.url) {
        let response = send_get_download(client, &url).await;
        match read_limited(response, &url, MAX_ARCHIVE_BYTES).await {
            Ok(bytes) => match verify_archive_signature(&bytes, &asset.signature, pubkey_base64) {
                Ok(()) => return Ok(bytes),
                Err(e) => last_err = Some(e),
            },
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| AppError::network("Failed to download CLI update package")))
}

/// Bound each response while streaming, including chunked transfers without a length.
async fn read_limited(
    response: reqwest::Result<reqwest::Response>,
    url: &str,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut response = response.map_err(|e| AppError::network(format_reqwest_error(&e)))?;
    ensure_success_status(&response, |detail| AppError::network_with_url(url, detail))?;
    let too_large = || AppError::network(format!("CLI update response exceeds {limit} bytes"));
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| AppError::network(format_reqwest_error(&e)))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub fn verify_archive_signature(
    archive_bytes: &[u8],
    signature_b64: &str,
    pubkey_base64: &str,
) -> Result<()> {
    let pk = PublicKey::from_base64(pubkey_base64.trim())
        .map_err(|e| AppError::other(format!("Invalid CLI update public key: {e}")))?;
    let sig_raw = BASE64
        .decode(signature_b64.trim())
        .map_err(|e| AppError::other(format!("Invalid base64 update signature: {e}")))?;
    let sig_text = std::str::from_utf8(&sig_raw)
        .map_err(|e| AppError::other(format!("Update signature is not UTF-8: {e}")))?;
    let sig = Signature::decode(sig_text)
        .map_err(|e| AppError::other(format!("Malformed minisign signature: {e}")))?;
    pk.verify(archive_bytes, &sig, true).map_err(|e| {
        AppError::other(format!(
            "CLI update package signature verification failed: {e}"
        ))
    })
}

pub fn extract_astr_binary(archive_bytes: &[u8], expected_name: &str) -> Result<Vec<u8>> {
    let decoder = flate2::read::GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| AppError::io(format!("Invalid CLI update tar archive: {e}")))?;
    for entry in entries {
        let entry = entry.map_err(|e| AppError::io(format!("Failed to read tar entry: {e}")))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|e| AppError::io(format!("Invalid tar entry path: {e}")))?;
        let normalized = path
            .to_string_lossy()
            .trim_start_matches("./")
            .replace('\\', "/");
        if normalized == expected_name {
            let mut buf = Vec::new();
            entry
                .take(MAX_BINARY_BYTES + 1)
                .read_to_end(&mut buf)
                .map_err(|e| AppError::io(format!("Failed to extract CLI binary: {e}")))?;
            if buf.is_empty() || buf.len() as u64 > MAX_BINARY_BYTES {
                return Err(AppError::io("Extracted CLI binary has invalid size"));
            }
            return Ok(buf);
        }
    }
    Err(AppError::io(format!(
        "CLI update archive does not contain '{expected_name}' at its root"
    )))
}

async fn stage_binary(target_exe: &Path, bytes: &[u8], version: &str) -> Result<PathBuf> {
    let dir = target_exe.parent().ok_or_else(|| {
        AppError::io(format!(
            "Target binary has no parent directory: {}",
            target_exe.display()
        ))
    })?;

    let ext = if cfg!(windows) { ".exe" } else { "" };
    let staged = dir.join(format!(
        "astr.staging-{}{}",
        uuid::Uuid::new_v4().simple(),
        ext
    ));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create_new(&staged)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(target_exe)
                .ok()
                .map(|m| m.permissions().mode() | 0o111)
                .unwrap_or(0o755);
            fs::set_permissions(&staged, fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = fs::remove_file(&staged);
        return Err(AppError::io(format!(
            "Failed to write staged update binary {}: {e}",
            staged.display()
        )));
    }

    if !has_version(&staged, version).await {
        let _ = fs::remove_file(&staged);
        return Err(AppError::process(format!(
            "Staged update binary failed its --version check (expected {version}): {}",
            staged.display()
        )));
    }

    Ok(staged)
}

async fn has_version(exe: &Path, version: &str) -> bool {
    let check = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(exe)
            .arg("--version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    matches!(check, Ok(Ok(output)) if output.status.success()
        && String::from_utf8_lossy(&output.stdout).split_whitespace().next_back() == Some(version))
}

/// Independent of --data-dir. Keep the lock file in place so every updater
/// opens the same inode even after replacing the executable or releasing the lock.
fn lock_installation(target: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(target.with_file_name(".astr-update.lock"))?;
    file.try_lock().map_err(|e| {
        AppError::process_locking(format!("Cannot lock {} for update: {e}", target.display()))
    })?;
    Ok(file)
}

/// Use one same-directory rename. If the OS cannot replace an in-use file,
/// preserve the working installation and let the user choose when to retry.
fn replace_binary(target_exe: &Path, staged: &Path) -> Result<()> {
    fs::rename(staged, target_exe).map_err(|e| {
        AppError::process_locking(format!(
            "Cannot replace {}: {e}. If locked, stop the daemon manually when convenient and retry.",
            target_exe.display()
        ))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    const TEST_PUBKEY: &str = "RWSspQwoWQR80MToJged43+fj8+XPZbBkz5MGHFTSxlE94nrW4YHoaZ+";
    const UNIX_ARCHIVE_B64: &str = "H4sICG9iNmsC/3BrZy50YXIA7dK7CsJAEAXQrfMVK/ZmwTzwc1aJRASFJP6/SxrBXhE8Z4p7mWaayfMyhQ9LRd+2axbvmdK+f/V133VNE2IKX/CYlzyVk+E/bTf18XKr57EaTuM9nvN1iLn8RDzsylQBAAAAAAAAAACA3/QEnc0gmwAoAAA=";
    const UNIX_SIG_B64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTc3BRd29XUVI4MEdLajZhSHlhUUo0TlZtRXJwZUZKSHB6RVdndlcvWGh6VTB6RDJ5b090d1dHL0N1dUhDZ0xFY1dRdGNBRGdTd21ZV2xSY1BHdXlzQnFEMVF6RFcySWdrPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4NzI2MjY2CWZpbGU6cGtnLnRhci5negpZTXZuWEpnYnN3aUdoMHBzek9NTmhCbCtkSWZlbEhITjF4bG0wN0ZZM0ZuTy8yMXUrTkNEOFYva3pzOWNMTDk4RWNEdFkvRlFtbmtuRjNsS1hDeE5EUT09Cg==";
    const WIN_ARCHIVE_B64: &str = "H4sICG9iNmsC/3BrZy50YXIA7dIxCoNAEIXhqXOKOYEssuIpcoF0E1xBIhp2DcbbZ9lGsE8I+H/NG17zmrG0xCq8g3yRy9qmKZkd0znv97v0ra9rUSc/8EqLxTwp53S9aW+PoJb/QNdh6uY16X2YLG76tG2crbsIAAAAAAAAAAAAAAAAAODvfAAMn6oiACgAAA==";
    const WIN_SIG_B64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTc3BRd29XUVI4MENCRmhmeHVBTHpIeTFmRCtKOW04YS9pZ3A3NXYyaWJGS2JNb3FsdzJHR25VcVM5WVlMK1pib1dQSlJ3akFoZDFqc1YwdFByTzJ5YUxCc2RGcEdTeUE0PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4NzI2MjY2CWZpbGU6cGtnLnRhci5negpoNUJrcHBnbi9jSnF5MUx6Z3ZyZnZBenBIbUFZL2RBS2ZYT1hmNU54YzVwakRXVjkwNzRSL2ZlQzhrUmZWL0tWT1VIZHpabytwVTdvRHFKYUpCdTNCQT09Cg==";

    fn decode_b64(s: &str) -> Vec<u8> {
        BASE64.decode(s).expect("valid fixture base64")
    }

    #[test]
    fn default_pubkey_matches_tauri_updater_config() {
        let conf: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tauri.conf.json"
        )))
        .expect("tauri.conf.json");
        let encoded = conf["plugins"]["updater"]["pubkey"]
            .as_str()
            .expect("updater pubkey");
        let decoded =
            String::from_utf8(BASE64.decode(encoded).expect("pubkey base64")).expect("pubkey utf8");
        let line = decoded.lines().nth(1).map(str::trim).expect("pubkey line");
        assert_eq!(line, DEFAULT_UPDATE_PUBKEY);
    }

    #[test]
    fn platform_keys_cover_all_release_targets() {
        assert_eq!(
            platform_key_for("macos", "aarch64").ok(),
            Some("cli-darwin-aarch64")
        );
        assert_eq!(
            platform_key_for("macos", "x86_64").ok(),
            Some("cli-darwin-x86_64")
        );
        assert_eq!(
            platform_key_for("linux", "x86_64").ok(),
            Some("cli-linux-x86_64")
        );
        assert_eq!(
            platform_key_for("linux", "aarch64").ok(),
            Some("cli-linux-aarch64")
        );
        assert_eq!(
            platform_key_for("windows", "x86_64").ok(),
            Some("cli-windows-x86_64")
        );
        assert_eq!(
            platform_key_for("windows", "aarch64").ok(),
            Some("cli-windows-aarch64")
        );
        assert!(platform_key_for("freebsd", "x86_64").is_err());
        assert_eq!(
            manifest_url_for_version("v0.4.0"),
            "https://github.com/AstrBotDevs/astrbot-launcher/releases/download/v0.4.0/astr.json"
        );
    }

    #[test]
    fn manifest_requires_protocol_version() {
        let json = serde_json::json!({
            "version": "9.9.9",
            "notes": "notes",
            "pub_date": "2026-01-01T00:00:00Z",
            "platforms": {
                "cli-darwin-aarch64": {
                    "url": "https://example.com/astr-aarch64-apple-darwin.tar.gz",
                    "signature": "cli-sig",
                    "protocol_version": 1
                }
            }
        });
        let manifest: CliReleaseManifest =
            serde_json::from_value(json.clone()).expect("parse manifest");
        assert_eq!(manifest.version, "9.9.9");
        assert_eq!(manifest.platforms.len(), 1);
        let asset = manifest
            .platforms
            .get("cli-darwin-aarch64")
            .expect("cli asset");
        assert_eq!(asset.protocol_version, 1);
        let mut missing = json;
        missing["platforms"]["cli-darwin-aarch64"]
            .as_object_mut()
            .expect("platform")
            .remove("protocol_version");
        assert!(serde_json::from_value::<CliReleaseManifest>(missing).is_err());
    }

    #[test]
    fn signature_verification_checks_exact_bytes_and_key() {
        let archive = decode_b64(UNIX_ARCHIVE_B64);
        verify_archive_signature(&archive, UNIX_SIG_B64, TEST_PUBKEY)
            .expect("valid unix signature");
        verify_archive_signature(&decode_b64(WIN_ARCHIVE_B64), WIN_SIG_B64, TEST_PUBKEY)
            .expect("valid windows signature");

        let mut tampered = archive.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(verify_archive_signature(&tampered, UNIX_SIG_B64, TEST_PUBKEY).is_err());
        assert!(verify_archive_signature(&archive, UNIX_SIG_B64, DEFAULT_UPDATE_PUBKEY).is_err());
        assert!(verify_archive_signature(&archive, "not-base64!!", TEST_PUBKEY).is_err());
    }

    #[test]
    fn extracts_root_binary_for_unix_and_windows_archives() {
        let unix_bin =
            extract_astr_binary(&decode_b64(UNIX_ARCHIVE_B64), "astr").expect("unix bin");
        assert_eq!(unix_bin, b"#!/bin/sh\necho fake astr 9.9.9\n");

        let win_bin =
            extract_astr_binary(&decode_b64(WIN_ARCHIVE_B64), "astr.exe").expect("win bin");
        assert_eq!(win_bin, b"MZ fake astr windows binary payload\n");

        assert!(extract_astr_binary(&decode_b64(WIN_ARCHIVE_B64), "missing").is_err());
        assert!(extract_astr_binary(b"not a tarball", "astr").is_err());
    }

    #[test]
    fn updates_lock_the_installation_and_failed_rename_preserves_the_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join(expected_binary_name());
        let staged = dir.path().join("staged-bin");
        fs::write(&target, b"old-binary").expect("write old");
        fs::write(&staged, b"new-binary").expect("write staged");

        let guard = lock_installation(&target).expect("first updater");
        assert!(lock_installation(&target).is_err());
        replace_binary(&target, &staged).expect("replace binary");
        assert!(lock_installation(&target).is_err());
        drop(guard);
        assert!(lock_installation(&target).is_ok());
        assert_eq!(fs::read(&target).expect("read new"), b"new-binary");
        assert!(!staged.exists());

        replace_binary(&target, &dir.path().join("missing-staged"))
            .expect_err("missing staged fails and restores original");
        assert_eq!(fs::read(&target).expect("original restored"), b"new-binary");

        assert!(is_inside_app_bundle(Path::new(
            "/Applications/Foo.app/Contents/MacOS/astr"
        )));
        assert!(!is_inside_app_bundle(Path::new("/usr/local/bin/astr")));
    }

    #[tokio::test]
    async fn chunked_download_limit_is_enforced_without_content_length() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut buf = [0; 4096];
            let _ = stream.read(&mut buf).await.expect("request");
            stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n").await.expect("response");
        });
        let response = Client::builder()
            .no_proxy()
            .build()
            .expect("client")
            .get(&url)
            .send()
            .await;
        let err = read_limited(response, &url, 5)
            .await
            .expect_err("response over limit");
        assert!(err.message().contains("exceeds 5 bytes"));
        server.await.expect("fixture server");
    }

    #[cfg(unix)]
    async fn spawn_fixture_server(
        build_routes: impl FnOnce(&str) -> Vec<(&'static str, String, Vec<u8>)>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let base = format!("http://{addr}");
        let routes = Arc::new(build_routes(&base));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 1024];
                    loop {
                        let Ok(n) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let req = String::from_utf8_lossy(&buf).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("");
                    for (route_path, content_type, body) in routes.iter() {
                        if *route_path == path {
                            let headers = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(headers.as_bytes()).await;
                            let _ = stream.write_all(body).await;
                            let _ = stream.shutdown().await;
                            return;
                        }
                    }
                    let body = b"not found";
                    let headers = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(headers.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (base, handle)
    }

    #[cfg(unix)]
    fn build_manifest(base: &str, protocol_version: u32, signature: &str) -> Vec<u8> {
        let key = cli_platform_key().expect("platform key");
        let mut platforms = serde_json::Map::new();
        platforms.insert(
            key.to_string(),
            serde_json::json!({
                "url": format!("{base}/pkg.tar.gz"),
                "signature": signature,
                "protocol_version": protocol_version
            }),
        );
        serde_json::to_vec(&serde_json::json!({
            "version": "9.9.9",
            "platforms": platforms
        }))
        .expect("manifest json")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn plan_rejects_protocol_mismatch_even_for_pinned_versions() {
        let (base, server) = spawn_fixture_server(|base| {
            vec![(
                "/astr.json",
                "application/json".to_string(),
                build_manifest(base, PROTOCOL_VERSION + 100, UNIX_SIG_B64),
            )]
        })
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf()).expect("paths");
        let config = AppConfig::load(&paths).expect("config");
        let client = crate::network::build_http_client_from_config(&config).expect("client");

        let mut options = SelfUpdateOptions::new("1.0.0", dir.path().join("astr"));
        options.manifest_url = Some(format!("{base}/astr.json"));
        let err = plan_self_update(&client, &config, &options)
            .await
            .expect_err("protocol mismatch rejected");
        assert_eq!(err.kind(), ErrorKind::ProtocolMismatch);

        options.requested_version = Some("v9.9.9".to_string());
        let err = plan_self_update(&client, &config, &options)
            .await
            .expect_err("pinned mismatch rejected");
        assert_eq!(err.kind(), ErrorKind::ProtocolMismatch);
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn end_to_end_update_against_local_manifest_and_bad_signature_guard() {
        let archive = decode_b64(UNIX_ARCHIVE_B64);
        let (base, server) = spawn_fixture_server(|base| {
            let manifest = build_manifest(base, PROTOCOL_VERSION, UNIX_SIG_B64);
            vec![
                ("/astr.json", "application/json".to_string(), manifest),
                ("/pkg.tar.gz", "application/gzip".to_string(), archive),
            ]
        })
        .await;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf()).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");
        let config = AppConfig::load(&paths).expect("config");
        let client = crate::network::build_http_client_from_config(&config).expect("client");
        let target = dir.path().join(expected_binary_name());
        fs::write(&target, b"#!/bin/sh\necho astr 1.0.0\n").expect("write target");
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");
        }

        let mut options = SelfUpdateOptions::new("1.0.0", target.clone());
        options.manifest_url = Some(format!("{base}/astr.json"));
        options.pubkey_base64 = DEFAULT_UPDATE_PUBKEY.to_string();

        // Wrong pubkey fails verification before touching target binary.
        let bad_plan = plan_self_update(&client, &config, &options)
            .await
            .expect("plan");
        assert!(bad_plan.update_available);
        let err = apply_self_update(
            &client,
            &config,
            &paths,
            &crate::progress::NullSink,
            &options,
            &bad_plan,
        )
        .await
        .expect_err("wrong pubkey must fail signature verification");
        assert_eq!(err.kind(), ErrorKind::Other);
        assert_eq!(
            fs::read(&target).expect("untouched target"),
            b"#!/bin/sh\necho astr 1.0.0\n"
        );

        // Simulate an active daemon. A self-update must not try to acquire
        // its lock, shut it down, or disturb another client's transition.
        let _daemon = FileLock::try_acquire(&paths, "daemon").expect("daemon lock");
        use crate::daemon::transition::{self, DaemonTransition};
        transition::begin(&paths, DaemonTransition::Stopping);

        // Correct key succeeds and swaps executable binary.
        options.pubkey_base64 = TEST_PUBKEY.to_string();
        let plan = plan_self_update(&client, &config, &options)
            .await
            .expect("plan ok");
        let result = apply_self_update(
            &client,
            &config,
            &paths,
            &crate::progress::NullSink,
            &options,
            &plan,
        )
        .await
        .expect("apply update");
        assert!(result.updated);
        assert_eq!(result.current_version, "9.9.9");
        assert!(result.daemon_was_running);
        assert!(!result.daemon_restarted);
        assert_eq!(
            fs::read(&target).expect("read updated"),
            b"#!/bin/sh\necho fake astr 9.9.9\n"
        );
        assert_eq!(
            transition::current(&paths),
            Some(DaemonTransition::Stopping)
        );
        assert!(FileLock::is_held(&paths, "daemon").expect("still running"));

        // A plan made before the successful update must not replace it a second time.
        let stale = apply_self_update(
            &client,
            &config,
            &paths,
            &crate::progress::NullSink,
            &options,
            &plan,
        )
        .await
        .expect_err("stale plan");
        assert!(stale.message().contains("installed astr changed"));

        // Re-checking at the new version reports already latest.
        options.current_version = "9.9.9".to_string();
        let latest_plan = plan_self_update(&client, &config, &options)
            .await
            .expect("latest plan");
        assert!(!latest_plan.update_available);
        let noop = apply_self_update(
            &client,
            &config,
            &paths,
            &crate::progress::NullSink,
            &options,
            &latest_plan,
        )
        .await
        .expect("noop apply");
        assert!(!noop.updated);

        options.current_version = "10.0.0".into();
        assert!(
            !plan_self_update(&client, &config, &options)
                .await
                .expect("no automatic downgrade")
                .update_available
        );
        options.requested_version = Some("v9.9.9".into());
        assert!(
            plan_self_update(&client, &config, &options)
                .await
                .expect("explicit downgrade")
                .update_available
        );
        options.requested_version = Some("9.9.8".into());
        assert!(plan_self_update(&client, &config, &options).await.is_err());
        assert!(
            stage_binary(&target, b"#!/bin/sh\necho astr 1.0.0\n", "9.9.9")
                .await
                .is_err()
        );

        server.abort();
    }
}
