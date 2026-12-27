use std::ffi::{OsStr, OsString};

use reqwest::Client;
use serde::Deserialize;

use crate::config::AppConfig;
use crate::download::normalize_sha256_digest;
use crate::error::{AppError, Result};
use crate::network::net::{ensure_success_status, fetch_json, send_get};
use crate::network::{nodejs_mirror_root, npm_registry};
use crate::paths::{
    Paths, get_node_exe_path, get_npm_exe_path, get_npm_prefix_modules_dir, get_npx_exe_path,
};
use crate::platform::get_nodejs_os_arch;
use crate::progress::EventSink;

use super::common::{
    ArchiveFormat, ArchiveInstallSpec, acquire_component_lock, install_from_archive_with_progress,
};
use super::node_shim::generate_shims_with_env;
use super::types::ComponentId;

#[derive(Deserialize)]
struct NodeVersionEntry {
    version: String,
    lts: LtsField,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum LtsField {
    Bool(#[allow(dead_code)] bool),
    Name(#[allow(dead_code)] String),
}

impl LtsField {
    fn is_lts(&self) -> bool {
        matches!(self, Self::Name(_))
    }
}

fn npm_cache_dir(paths: &Paths) -> std::path::PathBuf {
    paths.component_dir("nodejs").join(".npm_cache")
}

/// Check whether Node.js (LTS) is installed.
pub fn is_nodejs_installed(paths: &Paths) -> bool {
    let dir = paths.component_dir("nodejs");
    let exe = get_node_exe_path(&dir);
    exe.exists()
}

/// Build Node.js environment variables (component-level isolation).
///
/// Returns a list of (key, value) pairs. Each npm config variable is emitted in
/// both uppercase and lowercase forms for maximum compatibility.
/// Returns an empty vec if Node.js is not installed.
pub fn build_nodejs_env_vars(paths: &Paths, config: &AppConfig) -> Vec<(OsString, OsString)> {
    let nodejs_dir = paths.component_dir("nodejs");
    if !get_node_exe_path(&nodejs_dir).exists() {
        return Vec::new();
    }

    let npm_prefix = nodejs_dir;
    let npm_cache = npm_cache_dir(paths);

    // Ensure directories exist
    if let Err(e) = std::fs::create_dir_all(&npm_prefix) {
        log::warn!("Failed to create npm prefix dir {:?}: {}", npm_prefix, e);
    }
    if let Err(e) = std::fs::create_dir_all(&npm_cache) {
        log::warn!("Failed to create npm cache dir {:?}: {}", npm_cache, e);
    }

    let modules_dir = get_npm_prefix_modules_dir(&npm_prefix);

    let mut vars: Vec<(OsString, OsString)> = Vec::new();

    // Helper: push both UPPER and lower case versions
    let mut push_both = |upper: &str, lower: &str, val: &OsStr| {
        vars.push((upper.into(), val.to_os_string()));
        vars.push((lower.into(), val.to_os_string()));
    };

    push_both("NODE_PATH", "node_path", modules_dir.as_os_str());
    push_both(
        "NPM_CONFIG_PREFIX",
        "npm_config_prefix",
        npm_prefix.as_os_str(),
    );
    push_both(
        "NPM_CONFIG_CACHE",
        "npm_config_cache",
        npm_cache.as_os_str(),
    );

    // Point globalconfig / userconfig to files inside our prefix so npm never
    // reads the system-wide or user-level npmrc that could override isolation.
    let global_npmrc = npm_prefix.join("etc").join("npmrc");
    push_both(
        "NPM_CONFIG_GLOBALCONFIG",
        "npm_config_globalconfig",
        global_npmrc.as_os_str(),
    );
    // npm-globalconfig is an alias recognised by some npm versions
    push_both(
        "NPM_CONFIG_NPM_GLOBALCONFIG",
        "npm_config_npm_globalconfig",
        global_npmrc.as_os_str(),
    );
    let user_npmrc = npm_prefix.join(".npmrc");
    push_both(
        "NPM_CONFIG_USERCONFIG",
        "npm_config_userconfig",
        user_npmrc.as_os_str(),
    );

    if let Some(registry) = npm_registry(config) {
        push_both(
            "NPM_CONFIG_REGISTRY",
            "npm_config_registry",
            OsStr::new(&registry),
        );
    }

    vars
}

/// Install Node.js LTS if not already installed.
pub(super) async fn install_nodejs(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    let _lock = acquire_component_lock(paths, ComponentId::Nodejs)?;
    if is_nodejs_installed(paths) {
        return Ok("Node.js (LTS) 已安装".to_string());
    }
    let version = do_install_nodejs(client, paths, config, sink).await?;
    Ok(format!("已安装 Node.js (LTS): {}", version))
}

/// Uninstall Node.js LTS.
pub(super) fn uninstall_nodejs(paths: &Paths) -> Result<String> {
    let _lock = acquire_component_lock(paths, ComponentId::Nodejs)?;
    let dir = paths.component_dir("nodejs");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| AppError::io(format!("Failed to remove Node.js: {}", e)))?;
        Ok("已卸载 Node.js (LTS)".to_string())
    } else {
        Ok("Node.js (LTS) 组件未安装".to_string())
    }
}

/// Reinstall Node.js LTS (always removes existing and re-downloads).
pub(super) async fn reinstall_nodejs(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    let _lock = acquire_component_lock(paths, ComponentId::Nodejs)?;
    let version = do_install_nodejs(client, paths, config, sink).await?;
    Ok(format!("已重新安装 Node.js (LTS): {}", version))
}

async fn do_install_nodejs(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    let target_dir = paths.component_dir("nodejs");

    // Determine mirror URL
    let mirror = nodejs_mirror_root(config);

    // Fetch version index and find latest LTS
    let index_url = format!("{}/index.json", mirror);
    let versions: Vec<NodeVersionEntry> = fetch_json(client, &index_url).await?;

    let lts_entry = versions
        .iter()
        .find(|e| e.lts.is_lts())
        .ok_or_else(|| AppError::io("No LTS version found in Node.js version index"))?;

    let version = &lts_entry.version;

    // Determine platform
    let (os, arch) =
        get_nodejs_os_arch().map_err(|e| AppError::io(format!("Unsupported platform: {}", e)))?;

    // Build download URL
    let is_windows = os == "win";
    let ext = if is_windows { "zip" } else { "tar.gz" };
    let filename = format!("node-{}-{}-{}.{}", version, os, arch, ext);
    let download_url = format!("{}/{}/{}", mirror, version, filename);
    let expected_sha256 = fetch_nodejs_shasum(client, &mirror, version, &filename).await;

    let archive_name = if is_windows {
        "node.zip"
    } else {
        "node.tar.gz"
    };
    let archive_format = if is_windows {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    };
    install_from_archive_with_progress(
        client,
        ArchiveInstallSpec {
            download_url: &download_url,
            target_dir: &target_dir,
            archive_name,
            archive_format,
            // Must match component id (ComponentId::Nodejs.as_str() == "nodejs").
            progress_id: ComponentId::Nodejs.as_str(),
            expected_sha256: expected_sha256.as_deref(),
        },
        sink,
        |staged_dir| verify_nodejs_executables(staged_dir, version),
    )
    .await?;

    // Generate shim scripts immediately so node/npm/npx are ready to use.
    let env_vars = build_nodejs_env_vars(paths, config);
    generate_shims_with_env(paths, &env_vars)?;

    Ok(version.clone())
}

/// Fetch the SHA-256 entry for `filename` from the mirror's `SHASUMS256.txt`.
async fn fetch_nodejs_shasum(
    client: &Client,
    mirror: &str,
    version: &str,
    filename: &str,
) -> Option<String> {
    let url = format!("{mirror}/{version}/SHASUMS256.txt");
    let body = match send_get(client, &url, false).await {
        Ok(resp) => match ensure_success_status(&resp, AppError::network) {
            Ok(()) => resp.text().await.ok(),
            Err(e) => {
                log::debug!("Failed to fetch Node.js checksums from {url}: {e}");
                None
            }
        },
        Err(e) => {
            log::debug!("Failed to fetch Node.js checksums from {url}: {e}");
            None
        }
    }?;

    for line in body.lines() {
        let mut parts = line.split_whitespace();
        let (Some(digest), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if name.trim_start_matches('*') == filename {
            return normalize_sha256_digest(digest);
        }
    }
    log::debug!("No SHA-256 entry for {filename} in {url}");
    None
}

fn verify_nodejs_executables(target_dir: &std::path::Path, version: &str) -> Result<()> {
    let node_exe = get_node_exe_path(target_dir);
    if !node_exe.exists() {
        return Err(AppError::io(format!(
            "Node.js {} extracted but node executable not found: {:?}",
            version, node_exe
        )));
    }
    let npm_exe = get_npm_exe_path(target_dir);
    if !npm_exe.exists() {
        return Err(AppError::io(format!(
            "Node.js {} extracted but npm executable not found: {:?}",
            version, npm_exe
        )));
    }
    let npx_exe = get_npx_exe_path(target_dir);
    if !npx_exe.exists() {
        return Err(AppError::io(format!(
            "Node.js {} extracted but npx executable not found: {:?}",
            version, npx_exe
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::{build_nodejs_env_vars, is_nodejs_installed};
    use crate::config::AppConfig;
    use crate::paths::{Paths, get_node_exe_path};

    #[test]
    fn nodejs_env_vars_are_isolated_and_respect_registry() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        let mut config = AppConfig::default();
        assert!(build_nodejs_env_vars(&paths, &config).is_empty());

        let node_dir = paths.component_dir("nodejs");
        std::fs::create_dir_all(&node_dir).expect("create node dir");
        let node_exe = get_node_exe_path(&node_dir);
        if let Some(parent) = node_exe.parent() {
            std::fs::create_dir_all(parent).expect("create bin dir");
        }
        std::fs::write(&node_exe, b"node").expect("write fake node");
        assert!(is_nodejs_installed(&paths));

        config.npm_registry = "https://registry.example/".to_string();
        let vars = build_nodejs_env_vars(&paths, &config);
        let lookup = |key: &str| {
            vars.iter()
                .find(|(k, _)| k.to_str() == Some(key))
                .map(|(_, v)| v.to_string_lossy().into_owned())
        };

        assert_eq!(
            lookup("NPM_CONFIG_REGISTRY").as_deref(),
            Some("https://registry.example/")
        );
        assert_eq!(
            lookup("npm_config_registry").as_deref(),
            Some("https://registry.example/")
        );
        assert_eq!(
            lookup("NPM_CONFIG_PREFIX"),
            Some(node_dir.to_string_lossy().into_owned())
        );
        assert_eq!(
            lookup("NPM_CONFIG_CACHE"),
            Some(node_dir.join(".npm_cache").to_string_lossy().into_owned())
        );
        assert!(node_dir.join(".npm_cache").is_dir());
    }
}
