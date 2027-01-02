use std::cmp::Ordering;

use astr_cli_lib::config::AppManifest;
use astr_cli_lib::download::{CleanupWarning, download_version, remove_version};
use astr_cli_lib::github::{GitHubRelease, fetch_releases as core_fetch_releases};
use astr_cli_lib::network::net::fetch_json;
use serde::Deserialize;
use tauri::State;

use crate::commands::config_cmds::launcher_release_notes_url;
use crate::error::{AppError, Result};
use crate::state::AppState;

/// Single semver authority: strips the leading `v` and parses, else None.
fn parse_semver(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.trim_start_matches('v')).ok()
}

/// Three-way comparison used by `compare_versions` (and anywhere the GUI
/// asks "which release is newer"). Unparseable tags compare equal.
pub fn compare_semver(a: &str, b: &str) -> i32 {
    match (parse_semver(a), parse_semver(b)) {
        (Some(va), Some(vb)) => match va.cmp(&vb) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        },
        _ => 0,
    }
}

#[tauri::command]
pub fn compare_versions(a: String, b: String) -> i32 {
    compare_semver(&a, &b)
}

/// Newest first; unparseable tags sink below real versions with a stable
/// string-compare fallback.
fn sort_installed_versions_semver(versions: &mut [String]) {
    versions.sort_by(|a, b| match (parse_semver(a), parse_semver(b)) {
        (Some(va), Some(vb)) => vb.cmp(&va),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b.cmp(a),
    });
}

#[tauri::command]
pub async fn list_versions(state: State<'_, AppState>) -> Result<Vec<String>> {
    let paths = state.ctx.read().await.paths.clone();
    tokio::task::spawn_blocking(move || {
        let manifest = AppManifest::load(&paths)?;
        let mut versions: Vec<_> = manifest
            .installed_versions
            .iter()
            .map(|v| v.version.clone())
            .collect();
        sort_installed_versions_semver(&mut versions);
        Ok::<_, astr_cli_lib::error::AppError>(versions)
    })
    .await
    .map_err(|e| AppError::process(format!("List versions task failed: {e}")))?
    .map_err(Into::into)
}

#[tauri::command]
pub async fn fetch_releases(
    state: State<'_, AppState>,
    force_refresh: Option<bool>,
) -> Result<Vec<GitHubRelease>> {
    if let Ok(mut writer) = state.ctx.try_write() {
        writer.reload_config_if_changed()?;
    }
    let ctx = state.ctx.read().await;
    let mut releases = core_fetch_releases(
        &ctx.client,
        &ctx.paths,
        &ctx.config,
        force_refresh.unwrap_or(false),
    )
    .await?;
    drop(ctx);
    // Keep assets and their verification digests in the backend cache only.
    for release in &mut releases {
        release.assets.clear();
    }
    Ok(releases)
}

#[tauri::command]
pub async fn fetch_launcher_release_notes(
    state: State<'_, AppState>,
    version: String,
) -> Result<Option<String>> {
    if let Ok(mut writer) = state.ctx.try_write() {
        writer.reload_config_if_changed()?;
    }
    let ctx = state.ctx.read().await;
    let url = launcher_release_notes_url(
        ctx.config.mainland_acceleration,
        &ctx.config.github_proxy,
        version.trim_start_matches('v'),
    );
    #[derive(Deserialize)]
    struct ReleaseNotes {
        body: Option<String>,
    }
    let notes: ReleaseNotes = fetch_json(&ctx.client, &url).await?;
    drop(ctx);
    Ok(notes.body)
}

#[tauri::command]
pub async fn install_version(state: State<'_, AppState>, version: String) -> Result<()> {
    let ctx = crate::commands::refreshed_ctx(&state).await?;
    download_version(
        &ctx.client,
        &ctx.paths,
        &ctx.config,
        &version,
        Some(ctx.sink()),
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn uninstall_version(
    state: State<'_, AppState>,
    version: String,
) -> Result<Vec<CleanupWarning>> {
    let paths = state.ctx.read().await.paths.clone();
    // The in-use refusal lives in `remove_version` itself (single authority):
    // while any instance points at the version, the archive stays. The GUI
    // offers no cascade-delete, so the core refusal is the whole policy.
    let warnings = tokio::task::spawn_blocking(move || remove_version(&paths, &version))
        .await
        .map_err(|e| AppError::process(format!("Uninstall version task failed: {e}")))??;
    Ok(warnings)
}
