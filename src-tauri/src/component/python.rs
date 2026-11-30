use std::path::{Path, PathBuf};

use reqwest::Client;
use tauri::AppHandle;
use tokio::process::Command;
use tokio::sync::Mutex;

use super::common::install_from_archive_with_progress;
use super::types::ComponentId;
use crate::archive::ArchiveFormat;
use crate::config::{load_config, AppConfig};
use crate::error::{AppError, Result};
use crate::github::fetch_python_releases;
use crate::network_config;
use crate::platform::{
    find_python_asset_for_version, get_python310_asset, get_python310_mainland_asset,
};
use crate::utils::net::{ensure_success_status, send_get};
use crate::utils::paths::{get_python_exe_path, get_python_runtime_dir, get_venv_python};

#[derive(Clone, Copy)]
pub(super) enum PythonRuntime {
    Py310,
    Py312,
}

impl PythonRuntime {
    fn component_id(self) -> ComponentId {
        match self {
            Self::Py310 => ComponentId::PythonCompat,
            Self::Py312 => ComponentId::Python,
        }
    }

    fn dir(self) -> PathBuf {
        get_python_runtime_dir(match self {
            Self::Py310 => "py310",
            Self::Py312 => "py312",
        })
    }

    fn operation_lock(self) -> &'static Mutex<()> {
        static PY310: Mutex<()> = Mutex::const_new(());
        static PY312: Mutex<()> = Mutex::const_new(());

        match self {
            Self::Py310 => &PY310,
            Self::Py312 => &PY312,
        }
    }

    pub(super) fn is_installed(self) -> bool {
        get_python_exe_path(&self.dir()).is_file()
    }

    pub(super) async fn install(
        self,
        client: &Client,
        app_handle: Option<&AppHandle>,
    ) -> Result<String> {
        let _guard = self.operation_lock().lock().await;
        if self.is_installed() {
            return Ok(format!("{} 已安装", self.component_id().display_name()));
        }

        let version = self.download(client, app_handle).await?;
        Ok(format!("已安装 Python {}", version))
    }

    pub(super) fn uninstall(self) -> Result<String> {
        let _guard = self.operation_lock().blocking_lock();
        let name = self.component_id().display_name();
        match std::fs::remove_dir_all(self.dir()) {
            Ok(()) => Ok(format!("已卸载 {}", name)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(format!("{} 未安装", name)),
            Err(e) => Err(AppError::io(format!("Failed to remove {}: {}", name, e))),
        }
    }

    pub(super) async fn reinstall(
        self,
        client: &Client,
        app_handle: Option<&AppHandle>,
    ) -> Result<String> {
        let _guard = self.operation_lock().lock().await;
        let version = self.download(client, app_handle).await?;
        Ok(format!("已重新安装 Python {}", version))
    }

    async fn download(self, client: &Client, app_handle: Option<&AppHandle>) -> Result<String> {
        let major_version = match self {
            Self::Py310 => "3.10",
            Self::Py312 => "3.12",
        };
        install_python_version(
            client,
            major_version,
            &self.dir(),
            self.component_id().as_str(),
            app_handle,
        )
        .await
    }
}

/// AstrBot v4.14.7 introduced the Python 3.12 requirement.
fn runtime_for_version(version: &str) -> PythonRuntime {
    let version = version.strip_prefix('v').unwrap_or(version);
    let mut parts = version
        .split(['.', '-', '+'])
        .map_while(|part| part.parse::<u32>().ok());
    let Some(major) = parts.next() else {
        return PythonRuntime::Py312;
    };
    let minor = parts.next().unwrap_or_default();
    let patch = parts.next().unwrap_or_default();

    if (major, minor, patch) <= (4, 14, 6) {
        PythonRuntime::Py310
    } else {
        PythonRuntime::Py312
    }
}

/// Get the managed Python executable required by the given AstrBot version.
pub fn get_python_for_version(version: &str) -> Result<PathBuf> {
    let runtime = runtime_for_version(version);
    let executable = get_python_exe_path(&runtime.dir());
    match std::fs::metadata(&executable) {
        Ok(metadata) if metadata.is_file() => return Ok(executable),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(AppError::io(format!(
                "Failed to access Python executable {:?}: {}",
                executable, e
            )));
        }
        _ => {}
    }

    let component = runtime.component_id();
    Err(AppError::python_not_installed(
        component.as_str(),
        component.display_name(),
    ))
}

pub async fn pip_install_requirements(
    venv_python: &std::path::Path,
    core_path: &std::path::Path,
    config: &AppConfig,
) -> Result<()> {
    let requirements_path = core_path.join("requirements.txt");
    if !requirements_path.exists() {
        return Ok(());
    }

    let requirements_path_arg = requirements_path
        .to_str()
        .ok_or_else(|| AppError::io("requirements.txt path is not valid UTF-8"))?
        .to_string();
    let default_index = network_config::default_index(config);
    let new_path = crate::component::build_instance_path(venv_python, config.ignore_external_path)?;
    let proxy_env_vars = match network_config::proxy_env_vars(config) {
        Ok(vars) => vars,
        Err(e) => {
            log::warn!("Failed to prepare proxy env for pip install: {}", e);
            Vec::new()
        }
    };

    let mut cmd = Command::new(venv_python);
    cmd.arg("-m")
        .arg("pip")
        .arg("install")
        .arg("-r")
        .arg(&requirements_path_arg)
        .arg("-i")
        .arg(&default_index)
        .env("PATH", new_path)
        .env_remove("PYTHONHOME");
    crate::utils::proxy::apply_proxy_env(&mut cmd, &proxy_env_vars);

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }

    let output = cmd
        .output()
        .await
        .map_err(|e| AppError::python(format!("Failed to install requirements: {}", e)))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::python(format!(
            "Failed to install requirements: {}",
            stderr
        )));
    }

    Ok(())
}

/// Create a virtual environment using the selected Python executable.
pub async fn create_venv(venv_dir: &Path, python_exe: &Path) -> Result<()> {
    let venv_dir_arg = venv_dir
        .to_str()
        .ok_or_else(|| AppError::python(format!("venv path is not valid UTF-8: {:?}", venv_dir)))?
        .to_string();

    if venv_dir.exists() {
        let venv_python = get_venv_python(venv_dir);
        if venv_python.exists() {
            return Ok(());
        }
        // Venv directory exists but Python executable is missing or corrupted, remove and recreate.
        std::fs::remove_dir_all(venv_dir)
            .map_err(|e| AppError::python(format!("Failed to remove corrupted venv: {}", e)))?;
    }

    let mut cmd = Command::new(python_exe);

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }

    let output = cmd
        .args(["-m", "venv", &venv_dir_arg])
        .output()
        .await
        .map_err(|e| {
            log::error!("Failed to create venv: {}", e);
            AppError::python(format!("Failed to create venv: {}", e))
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::python(format!(
            "Failed to create venv: {}",
            stderr
        )));
    }

    log::debug!("Venv created at {:?}", venv_dir);

    Ok(())
}

/// Download and install a specific Python version to the given directory.
async fn install_python_version(
    client: &Client,
    major_version: &str,
    target_dir: &std::path::Path,
    progress_id: &'static str,
    app_handle: Option<&AppHandle>,
) -> Result<String> {
    let (url, python_version) = match load_config() {
        Ok(config) if network_config::mainland_acceleration(config.as_ref()) => {
            find_mainland_python_asset(client, major_version).await?
        }
        Ok(config) => {
            let (github_url, python_version) =
                find_github_python_asset(client, major_version).await?;

            (
                network_config::build_github_python_asset_download_url(
                    config.as_ref(),
                    &github_url,
                ),
                python_version,
            )
        }
        Err(_) => find_github_python_asset(client, major_version).await?,
    };

    let archive_path = target_dir.join("python.tar.gz");
    install_from_archive_with_progress(
        client,
        &url,
        target_dir,
        &archive_path,
        ArchiveFormat::TarGz,
        progress_id,
        app_handle,
    )
    .await?;

    let python_exe = get_python_exe_path(target_dir);
    if !python_exe.exists() {
        return Err(AppError::python(format!(
            "Python runtime extracted but executable not found: {:?}",
            python_exe
        )));
    }

    Ok(python_version)
}

async fn find_mainland_python_asset(
    client: &Client,
    major_version: &str,
) -> Result<(String, String)> {
    // The latest-only mirror no longer carries Python 3.10. Download its final
    // build from the mainland mirror's fixed release directory.
    if major_version == "3.10" {
        return get_python310_mainland_asset().map_err(AppError::python);
    }

    let asset_names = fetch_mainland_python_asset_names(client).await?;
    let (asset_name, version) =
        find_mainland_python_asset_for_version(&asset_names, major_version)?;
    let url = network_config::build_mainland_python_asset_download_url(&asset_name);
    Ok((url, version))
}

async fn find_github_python_asset(
    client: &Client,
    major_version: &str,
) -> Result<(String, String)> {
    if major_version == "3.10" {
        return get_python310_asset().map_err(AppError::python);
    }

    let releases = fetch_python_releases(client).await?;

    for release in &releases {
        if let Ok((url, version)) = find_python_asset_for_version(&release.assets, major_version) {
            return Ok((url, version));
        }
    }

    Err(AppError::python(format!(
        "No Python {} build found for current platform",
        major_version
    )))
}

async fn fetch_mainland_python_asset_names(client: &Client) -> Result<Vec<String>> {
    let url = network_config::MAINLAND_PYTHON_BUILD_STANDALONE_BASE;
    let resp = send_get(client, url, false)
        .await
        .map_err(|e| AppError::network(e.to_string()))?;
    ensure_success_status(&resp, AppError::network)?;
    let body = resp
        .text()
        .await
        .map_err(|e| AppError::network(format!("Failed to read response: {}", e)))?;

    let mut asset_names = Vec::new();

    for marker in ["href=\"", "href='"] {
        let mut rest = body.as_str();
        let quote = marker.chars().last().unwrap_or('"');

        while let Some(start) = rest.find(marker) {
            let fragment = &rest[start + marker.len()..];
            let Some(end) = fragment.find(quote) else {
                break;
            };
            push_python_asset_candidate(&mut asset_names, &fragment[..end]);
            rest = &fragment[end + 1..];
        }
    }

    if asset_names.is_empty() {
        for token in body.split_whitespace() {
            push_python_asset_candidate(&mut asset_names, token);
        }
    }

    if asset_names.is_empty() {
        return Err(AppError::python("Failed to parse python mirror asset list"));
    }

    Ok(asset_names)
}

fn push_python_asset_candidate(asset_names: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_matches('/');
    if trimmed.is_empty() || trimmed.starts_with('?') || trimmed.starts_with('#') {
        return;
    }

    let Some(name) = trimmed.rsplit('/').next() else {
        return;
    };
    let decoded_name = decode_url_path_segment(name);

    if !decoded_name.ends_with(".tar.gz") || asset_names.iter().any(|item| item == &decoded_name) {
        return;
    }

    asset_names.push(decoded_name);
}

fn find_mainland_python_asset_for_version(
    asset_names: &[String],
    major_version: &str,
) -> Result<(String, String)> {
    let arch_target = crate::platform::get_python_arch_target().map_err(AppError::python)?;
    let pattern_prefix = format!("cpython-{}", major_version);
    let pattern_suffix = format!("{}-install_only_stripped.tar.gz", arch_target);

    for asset_name in asset_names {
        if asset_name.starts_with(&pattern_prefix) && asset_name.ends_with(&pattern_suffix) {
            let version = asset_name
                .strip_prefix("cpython-")
                .and_then(|s| s.split('+').next())
                .unwrap_or(major_version);
            return Ok((asset_name.clone(), version.to_string()));
        }
    }

    Err(AppError::python(format!(
        "No Python {} asset found in mainland mirror for current platform",
        major_version
    )))
}

fn decode_url_path_segment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hi = hex_value(bytes[index + 1]);
            let lo = hex_value(bytes[index + 2]);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                decoded.push((hi << 4) | lo);
                index += 3;
                continue;
            }
        }

        decoded.push(bytes[index]);
        index += 1;
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{runtime_for_version, ComponentId};

    #[test]
    fn selects_component_for_astrbot_version() {
        for version in ["v3.5.0", "4.14", "v4.14.6", "v4.14.6+build.1"] {
            assert_eq!(
                runtime_for_version(version).component_id(),
                ComponentId::PythonCompat,
                "{version}"
            );
        }
        for version in ["4.14.7", "v4.14.7-beta.1", "v4.15.0", "v5.0.0"] {
            assert_eq!(
                runtime_for_version(version).component_id(),
                ComponentId::Python,
                "{version}"
            );
        }
    }
}
