use std::path::{Path, PathBuf};

use reqwest::Client;
use tokio::process::Command;

use crate::config::AppConfig;
use crate::download::normalize_sha256_digest;
use crate::error::{AppError, Result};
use crate::github::fetch_uv_latest_release;
use crate::network::proxy::apply_proxy_env_std;
use crate::network::{build_uv_download_url, default_index, proxy::apply_proxy_env};
use crate::paths::{Paths, get_uv_exe_path, get_uvx_exe_path, get_venv_python};
use crate::platform::get_uv_archive_name;
use crate::progress::EventSink;

use super::build_instance_path;
use super::common::{
    ArchiveFormat, ArchiveInstallSpec, acquire_component_lock, emit_deploy_progress,
    install_from_archive_with_progress, resolve_proxy_env_or_empty, suppress_console_window,
};
use super::types::ComponentId;

pub fn is_uv_installed(paths: &Paths) -> bool {
    let uv_dir = paths.component_dir("uv");
    let uv_exe = get_uv_exe_path(&uv_dir);
    let uvx_exe = get_uvx_exe_path(&uv_dir);
    uv_exe.exists() && uvx_exe.exists()
}

pub fn get_uv_executable(paths: &Paths) -> Result<PathBuf> {
    let uv_dir = paths.component_dir("uv");
    let uv_exe = get_uv_exe_path(&uv_dir);
    if uv_exe.exists() {
        Ok(uv_exe)
    } else {
        Err(AppError::other("uv 组件未安装"))
    }
}

pub fn clear_uv_cache(paths: &Paths) -> Result<()> {
    if !is_uv_installed(paths) {
        return Err(AppError::other("uv 组件未安装"));
    }

    let mut cmd = std::process::Command::new(get_uv_executable(paths)?);
    let cache_dir = paths.uv_cache_dir();
    cmd.arg("cache")
        .arg("clean")
        .arg("--cache-dir")
        .arg(&cache_dir)
        .env("UV_CACHE_DIR", &cache_dir)
        .env("UV_NO_CONFIG", "1")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");

    let config = AppConfig::load(paths).unwrap_or_else(|e| {
        log::warn!("Failed to load config for uv cache clean: {}", e);
        AppConfig::default()
    });
    let proxy_vars = resolve_proxy_env_or_empty(&config, "uv cache clean");
    apply_proxy_env_std(&mut cmd, &proxy_vars);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }

    let output = cmd
        .output()
        .map_err(|e| AppError::io(format!("无法运行 uv 缓存清理: {}", e)))?;
    if !output.status.success() {
        return Err(AppError::io(format!(
            "uv 缓存清理失败 ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    log::info!("uv cache cleared");
    Ok(())
}

pub async fn uv_sync(
    paths: &Paths,
    config: &AppConfig,
    venv_dir: &Path,
    core_dir: &Path,
    sink: Option<&dyn EventSink>,
    id: &str,
) -> Result<()> {
    let uv_exe = get_uv_executable(paths)?;
    let venv_python = get_venv_python(venv_dir);

    let cache_dir = paths.uv_cache_dir();
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| AppError::io(format!("Failed to create uv cache dir: {}", e)))?;

    let index = default_index(config);
    let new_path = build_instance_path(paths, &venv_python, config.ignore_external_path)?;
    let proxy_vars = resolve_proxy_env_or_empty(config, "uv sync");

    emit_deploy_progress(sink, id, "deps", "Syncing dependencies with uv...");

    let mut cmd = Command::new(&uv_exe);
    cmd.arg("sync")
        .arg("--active")
        .arg("--no-managed-python")
        .arg("--no-python-downloads")
        .arg("--inexact")
        .arg("--python")
        .arg(&venv_python)
        .arg("--cache-dir")
        .arg(&cache_dir)
        .arg("--default-index")
        .arg(index)
        .current_dir(core_dir)
        .env("PATH", new_path)
        .env("VIRTUAL_ENV", venv_dir)
        .env("UV_CACHE_DIR", &cache_dir)
        .env("UV_NO_CONFIG", "1")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");
    apply_proxy_env(&mut cmd, &proxy_vars);
    suppress_console_window(&mut cmd);

    let output = cmd
        .output()
        .await
        .map_err(|e| AppError::python(format!("Failed to run uv sync: {}", e)))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::python(format!("uv sync failed: {}", stderr)));
    }

    emit_deploy_progress(sink, id, "deps", "Dependency sync complete");
    Ok(())
}

/// Install `requirements.txt` into the instance virtualenv using `uv pip install`
/// (for legacy cores that do not ship a `pyproject.toml`).
pub async fn uv_pip_install_requirements(
    paths: &Paths,
    config: &AppConfig,
    venv_dir: &Path,
    core_dir: &Path,
    sink: Option<&dyn EventSink>,
    id: &str,
) -> Result<()> {
    let requirements_path = core_dir.join("requirements.txt");
    if !requirements_path.exists() {
        return Ok(());
    }

    let uv_exe = get_uv_executable(paths)?;
    let venv_python = get_venv_python(venv_dir);
    let cache_dir = paths.uv_cache_dir();
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| AppError::io(format!("Failed to create uv cache dir: {}", e)))?;

    let index = default_index(config);
    let new_path = build_instance_path(paths, &venv_python, config.ignore_external_path)?;
    let proxy_vars = resolve_proxy_env_or_empty(config, "uv pip install");

    emit_deploy_progress(
        sink,
        id,
        "deps",
        "Installing requirements.txt dependencies with uv...",
    );

    let mut cmd = Command::new(&uv_exe);
    cmd.arg("pip")
        .arg("install")
        .arg("--python")
        .arg(&venv_python)
        .arg("--cache-dir")
        .arg(&cache_dir)
        .arg("--default-index")
        .arg(index)
        .arg("-r")
        .arg(&requirements_path)
        .current_dir(core_dir)
        .env("PATH", new_path)
        .env("VIRTUAL_ENV", venv_dir)
        .env("UV_CACHE_DIR", &cache_dir)
        .env("UV_NO_CONFIG", "1")
        .env("UV_NO_MANAGED_PYTHON", "1")
        .env("UV_PYTHON_DOWNLOADS", "never")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");
    apply_proxy_env(&mut cmd, &proxy_vars);
    suppress_console_window(&mut cmd);

    let output = cmd
        .output()
        .await
        .map_err(|e| AppError::python(format!("Failed to run uv pip install: {}", e)))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::python(format!(
            "uv pip install failed: {}",
            stderr
        )));
    }

    emit_deploy_progress(sink, id, "deps", "Dependencies installed");
    Ok(())
}

pub(super) async fn install_uv(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    let _lock = acquire_component_lock(paths, ComponentId::UV)?;
    if is_uv_installed(paths) {
        return Ok("uv 已安装".to_string());
    }
    let version = do_install_uv(client, paths, config, sink).await?;
    Ok(format!("已安装 uv: {}", version))
}

/// Uninstall uv.
pub(super) fn uninstall_uv(paths: &Paths) -> Result<String> {
    let _lock = acquire_component_lock(paths, ComponentId::UV)?;
    let dir = paths.component_dir("uv");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| AppError::io(format!("Failed to remove uv: {}", e)))?;
        Ok("已卸载 uv".to_string())
    } else {
        Ok("uv 组件未安装".to_string())
    }
}

pub(super) async fn reinstall_uv(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    let _lock = acquire_component_lock(paths, ComponentId::UV)?;
    let version = do_install_uv(client, paths, config, sink).await?;
    Ok(format!("已重新安装 uv: {}", version))
}

async fn detect_installed_uv_version(uv_exe: &Path) -> String {
    let mut cmd = Command::new(uv_exe);
    cmd.arg("--version")
        .env("UV_NO_CONFIG", "1")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");
    suppress_console_window(&mut cmd);

    match cmd.output().await {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let version = stdout.trim();
            if version.is_empty() {
                "latest".to_string()
            } else {
                version
                    .strip_prefix("uv ")
                    .unwrap_or(version)
                    .trim()
                    .to_string()
            }
        }
        Ok(output) => {
            log::warn!(
                "Failed to detect installed uv version, exit status: {}",
                output.status
            );
            "latest".to_string()
        }
        Err(e) => {
            log::warn!("Failed to run uv --version after install: {}", e);
            "latest".to_string()
        }
    }
}

async fn do_install_uv(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    let target_dir = paths.component_dir("uv");

    let archive_name =
        get_uv_archive_name().map_err(|e| AppError::io(format!("Unsupported platform: {}", e)))?;
    let download_url = build_uv_download_url(config, archive_name);
    // Best-effort lookup of the published SHA-256 digest; mirrors that only
    // expose `/latest/download/` can still install without release metadata.
    let expected_sha256 = fetch_uv_latest_release(client, config)
        .await
        .ok()
        .and_then(|release| {
            release
                .assets
                .into_iter()
                .find(|a| a.name == archive_name)
                .and_then(|a| a.digest)
                .and_then(|d| normalize_sha256_digest(&d))
        });

    let archive_format = if archive_name.ends_with(".zip") {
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
            progress_id: ComponentId::UV.as_str(),
            expected_sha256: expected_sha256.as_deref(),
        },
        sink,
        verify_uv_executables,
    )
    .await?;

    let uv_exe = get_uv_exe_path(&target_dir);
    Ok(detect_installed_uv_version(&uv_exe).await)
}

fn verify_uv_executables(target_dir: &Path) -> Result<()> {
    let uv_exe = get_uv_exe_path(target_dir);
    if !uv_exe.exists() {
        return Err(AppError::io(format!(
            "uv extracted but executable not found: {:?}",
            uv_exe
        )));
    }

    let uvx_exe = get_uvx_exe_path(target_dir);
    if !uvx_exe.exists() {
        return Err(AppError::io(format!(
            "uv extracted but uvx executable not found: {:?}",
            uvx_exe
        )));
    }
    Ok(())
}
