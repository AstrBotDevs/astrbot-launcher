use std::path::{Path, PathBuf};

use reqwest::Client;
use tokio::process::Command;

use crate::config::AppConfig;
use crate::error::{AppError, Result};
use crate::github::fetch_python_releases;
use crate::network::net::{ensure_success_status, send_get};
use crate::network::{
    MAINLAND_PYTHON_BUILD_STANDALONE_BASE, build_github_python_asset_download_url,
    build_mainland_python_asset_download_url, mainland_acceleration, proxy::apply_proxy_env,
};
use crate::paths::{Paths, get_python_exe_path, get_venv_python};
use crate::platform::{
    PythonAsset, find_python_asset_for_version, get_python_arch_target, get_python310_asset,
    get_python310_mainland_asset,
};
use crate::progress::EventSink;

use super::build_instance_path;
use super::common::{
    ArchiveFormat, ArchiveInstallSpec, acquire_component_lock, emit_deploy_progress,
    install_from_archive_with_progress, resolve_proxy_env_or_empty, suppress_console_window,
};
use super::types::ComponentId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonRuntime {
    Py312,
    Py310,
}

impl PythonRuntime {
    pub fn component_id(self) -> ComponentId {
        match self {
            Self::Py310 => ComponentId::PythonCompat,
            Self::Py312 => ComponentId::Python,
        }
    }

    fn dir(&self, paths: &Paths) -> PathBuf {
        paths.python_runtime_dir(match self {
            Self::Py310 => "py310",
            Self::Py312 => "py312",
        })
    }

    pub fn is_installed(&self, paths: &Paths) -> bool {
        get_python_exe_path(&self.dir(paths)).is_file()
    }

    pub fn python_exe(&self, paths: &Paths) -> PathBuf {
        get_python_exe_path(&self.dir(paths))
    }

    pub(super) async fn install(
        self,
        client: &Client,
        paths: &Paths,
        config: &AppConfig,
        sink: Option<&dyn EventSink>,
    ) -> Result<String> {
        let _lock = acquire_component_lock(paths, self.component_id())?;
        if self.is_installed(paths) {
            return Ok(format!("{} 已安装", self.component_id().display_name()));
        }

        let version = self.download(client, paths, config, sink).await?;
        Ok(format!("已安装 Python {}", version))
    }

    pub(super) fn uninstall(self, paths: &Paths) -> Result<String> {
        let _lock = acquire_component_lock(paths, self.component_id())?;
        let name = self.component_id().display_name();
        match std::fs::remove_dir_all(self.dir(paths)) {
            Ok(()) => Ok(format!("已卸载 {}", name)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(format!("{} 未安装", name)),
            Err(e) => Err(AppError::io(format!("Failed to remove {}: {}", name, e))),
        }
    }

    pub(super) async fn reinstall(
        self,
        client: &Client,
        paths: &Paths,
        config: &AppConfig,
        sink: Option<&dyn EventSink>,
    ) -> Result<String> {
        let _lock = acquire_component_lock(paths, self.component_id())?;
        let version = self.download(client, paths, config, sink).await?;
        Ok(format!("已重新安装 Python {}", version))
    }

    async fn download(
        self,
        client: &Client,
        paths: &Paths,
        config: &AppConfig,
        sink: Option<&dyn EventSink>,
    ) -> Result<String> {
        let major_version = match self {
            Self::Py310 => "3.10",
            Self::Py312 => "3.12",
        };
        install_python_version(
            client,
            config,
            major_version,
            &self.dir(paths),
            self.component_id().as_str(),
            sink,
        )
        .await
    }
}

/// AstrBot v4.14.7 introduced the Python 3.12 requirement.
pub fn runtime_for_version(version: &str) -> PythonRuntime {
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

/// Get the managed Python runtime and executable required by the given AstrBot version.
pub fn get_python_for_version(paths: &Paths, version: &str) -> Result<(PythonRuntime, PathBuf)> {
    let runtime = runtime_for_version(version);
    let executable = runtime.python_exe(paths);
    match std::fs::metadata(&executable) {
        Ok(metadata) if metadata.is_file() => return Ok((runtime, executable)),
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

/// Create a virtual environment using the selected managed Python runtime.
pub async fn create_venv(
    paths: &Paths,
    config: &AppConfig,
    runtime: PythonRuntime,
    venv_dir: &Path,
    sink: Option<&dyn EventSink>,
    id: &str,
) -> Result<()> {
    let component = runtime.component_id();
    let python_exe = runtime.python_exe(paths);
    match std::fs::metadata(&python_exe) {
        Ok(metadata) if metadata.is_file() => {}
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(AppError::io(format!(
                "Failed to access Python executable {:?}: {}",
                python_exe, e
            )));
        }
        _ => {
            return Err(AppError::python_not_installed(
                component.as_str(),
                component.display_name(),
            ));
        }
    }

    let venv_dir_arg = venv_dir
        .to_str()
        .ok_or_else(|| AppError::python(format!("venv path is not valid UTF-8: {:?}", venv_dir)))?
        .to_string();

    let venv_python = get_venv_python(venv_dir);
    if venv_dir.exists() {
        if venv_python.exists() {
            emit_deploy_progress(sink, id, "venv", "Virtual environment already exists");
            return Ok(());
        }
        // Venv directory exists but Python executable is missing or corrupted, remove and recreate.
        std::fs::remove_dir_all(venv_dir)
            .map_err(|e| AppError::python(format!("Failed to remove corrupted venv: {}", e)))?;
    }

    emit_deploy_progress(sink, id, "venv", "Creating virtual environment...");

    let new_path = build_instance_path(paths, &venv_python, config.ignore_external_path)?;
    let proxy_vars = resolve_proxy_env_or_empty(config, "create venv");

    let mut cmd = Command::new(&python_exe);
    cmd.args(["-m", "venv", &venv_dir_arg])
        .env("PATH", new_path)
        .env("VIRTUAL_ENV", venv_dir)
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");
    apply_proxy_env(&mut cmd, &proxy_vars);
    suppress_console_window(&mut cmd);

    let output = cmd.output().await.map_err(|e| {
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
    emit_deploy_progress(sink, id, "venv", "Virtual environment created");

    Ok(())
}

/// Download and install a specific Python version to the given directory.
async fn install_python_version(
    client: &Client,
    config: &AppConfig,
    major_version: &str,
    target_dir: &Path,
    progress_id: &str,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    let asset = if mainland_acceleration(config) {
        find_mainland_python_asset(client, major_version).await?
    } else {
        let github_asset = find_github_python_asset(client, config, major_version).await?;
        PythonAsset {
            url: build_github_python_asset_download_url(config, &github_asset.url),
            version: github_asset.version,
            sha256: github_asset.sha256,
        }
    };
    let python_version = asset.version.clone();

    install_from_archive_with_progress(
        client,
        ArchiveInstallSpec {
            download_url: &asset.url,
            target_dir,
            archive_name: "python.tar.gz",
            archive_format: ArchiveFormat::TarGz,
            progress_id,
            expected_sha256: asset.sha256.as_deref(),
        },
        sink,
        |staged_dir| {
            let python_exe = get_python_exe_path(staged_dir);
            if !python_exe.is_file() {
                return Err(AppError::python(format!(
                    "Python runtime extracted but executable not found: {:?}",
                    python_exe
                )));
            }
            Ok(())
        },
    )
    .await?;

    Ok(python_version)
}

async fn find_mainland_python_asset(client: &Client, major_version: &str) -> Result<PythonAsset> {
    // The latest-only mirror no longer carries Python 3.10. Download its final
    // build from the mainland mirror's fixed release directory.
    if major_version == "3.10" {
        return get_python310_mainland_asset();
    }

    let asset_names = fetch_mainland_python_asset_names(client).await?;
    let (asset_name, version) =
        find_mainland_python_asset_for_version(&asset_names, major_version)?;
    let url = build_mainland_python_asset_download_url(&asset_name);
    Ok(PythonAsset {
        url,
        version,
        sha256: None,
    })
}

async fn find_github_python_asset(
    client: &Client,
    config: &AppConfig,
    major_version: &str,
) -> Result<PythonAsset> {
    if major_version == "3.10" {
        return get_python310_asset();
    }

    let releases = fetch_python_releases(client, config).await?;

    for release in &releases {
        if let Ok(asset) = find_python_asset_for_version(&release.assets, major_version) {
            return Ok(asset);
        }
    }

    Err(AppError::python(format!(
        "No Python {} build found for current platform",
        major_version
    )))
}

async fn fetch_mainland_python_asset_names(client: &Client) -> Result<Vec<String>> {
    let resp = send_get(client, MAINLAND_PYTHON_BUILD_STANDALONE_BASE, false)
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
    let arch_target = get_python_arch_target()?;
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
#[allow(clippy::expect_used)]
mod tests {
    use super::{PythonRuntime, get_python_for_version, runtime_for_version};
    use crate::config::AppConfig;
    use crate::error::ErrorKind;
    use crate::paths::{Paths, get_python_exe_path};

    #[test]
    fn selects_component_for_astrbot_version() {
        for version in ["v3.5.0", "4.14", "v4.14.6", "v4.14.6+build.1"] {
            assert_eq!(
                runtime_for_version(version).component_id(),
                super::ComponentId::PythonCompat,
                "{version}"
            );
        }
        for version in ["4.14.7", "v4.14.7-beta.1", "v4.15.0", "v5.0.0"] {
            assert_eq!(
                runtime_for_version(version).component_id(),
                super::ComponentId::Python,
                "{version}"
            );
        }
    }

    #[test]
    fn get_python_for_version_returns_runtime_and_exe_or_not_installed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        let err = get_python_for_version(&paths, "v4.14.6").expect_err("not installed");
        assert_eq!(err.kind(), ErrorKind::PythonNotInstalled);
        assert_eq!(
            err.payload().get("component_id").map(String::as_str),
            Some("python_compat")
        );

        let py310_exe = get_python_exe_path(&paths.python_runtime_dir("py310"));
        std::fs::create_dir_all(py310_exe.parent().expect("parent")).expect("create dir");
        std::fs::write(&py310_exe, b"python").expect("write fake python");

        let (runtime, exe) = get_python_for_version(&paths, "v4.14.6").expect("py310 installed");
        assert_eq!(runtime, PythonRuntime::Py310);
        assert_eq!(exe, py310_exe);
        assert!(runtime.is_installed(&paths));
        assert!(!PythonRuntime::Py312.is_installed(&paths));

        let err = get_python_for_version(&paths, "v4.14.7").expect_err("py312 not installed");
        assert_eq!(
            err.payload().get("component_id").map(String::as_str),
            Some("python")
        );
    }

    #[tokio::test]
    async fn create_venv_requires_installed_runtime() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");
        let config = AppConfig::default();
        let venv_dir = paths.instance_venv_dir("default");

        let err = super::create_venv(
            &paths,
            &config,
            PythonRuntime::Py312,
            &venv_dir,
            None,
            "default",
        )
        .await
        .expect_err("missing runtime");
        assert_eq!(err.kind(), ErrorKind::PythonNotInstalled);
    }
}
