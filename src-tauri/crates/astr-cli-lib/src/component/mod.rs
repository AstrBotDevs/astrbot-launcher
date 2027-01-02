mod common;
mod node_shim;
mod nodejs;
mod python;
mod registry;
mod types;
mod uv;

use std::env;
use std::ffi::OsString;
use std::path::Path;

use reqwest::Client;

use crate::config::AppConfig;
use crate::error::{AppError, Result};

use crate::paths::{Paths, get_node_exe_path};
use crate::progress::{EventSink, ProgressEvent};

pub use node_shim::{generate_shims_with_env, get_nodejs_shim_dir};
pub use nodejs::build_nodejs_env_vars;
pub use python::{PythonRuntime, create_venv, get_python_for_version, runtime_for_version};
pub use types::{ComponentId, ComponentStatus, ComponentsSnapshot};
pub use uv::{clear_uv_cache, is_uv_installed, uv_pip_install_requirements, uv_sync};

/// Build a snapshot of all component statuses.
pub fn build_components_snapshot(paths: &Paths) -> ComponentsSnapshot {
    let components = registry::COMPONENT_DESCRIPTORS
        .iter()
        .map(|descriptor| {
            let id = descriptor.id;
            ComponentStatus {
                id: id.as_str().to_string(),
                installed: (descriptor.is_installed)(paths),
                display_name: id.display_name().to_string(),
                description: descriptor.description.to_string(),
            }
        })
        .collect();

    ComponentsSnapshot { components }
}

/// Check whether a component is currently installed.
pub fn is_component_installed(paths: &Paths, id: ComponentId) -> bool {
    registry::COMPONENT_DESCRIPTORS
        .iter()
        .find(|descriptor| descriptor.id == id)
        .map(|descriptor| (descriptor.is_installed)(paths))
        .unwrap_or(false)
}

/// Install a component by id, dispatching to the appropriate sub-module.
pub async fn install_component(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    id: ComponentId,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    log::info!("Installing component {:?}", id);
    let result = match id {
        ComponentId::Python => {
            PythonRuntime::Py312
                .install(client, paths, config, sink)
                .await
        }
        ComponentId::PythonCompat => {
            PythonRuntime::Py310
                .install(client, paths, config, sink)
                .await
        }
        ComponentId::Nodejs => nodejs::install_nodejs(client, paths, config, sink).await,
        ComponentId::UV => uv::install_uv(client, paths, config, sink).await,
    };

    match &result {
        Ok(_) => log::info!("Component {:?} installed successfully", id),
        Err(e) => log::error!("Failed to install component {:?}: {}", id, e),
    }

    result
}

/// Ensure a component is installed, automatically downloading and installing it
/// when missing. Concurrent callers serialize on the per-component file lock
/// inside `install_component`.
pub async fn ensure_component_installed(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    id: ComponentId,
    sink: Option<&dyn EventSink>,
) -> Result<()> {
    if is_component_installed(paths, id) {
        return Ok(());
    }
    if let Some(sink) = sink {
        sink.emit(ProgressEvent {
            kind: "deploy".to_string(),
            id: id.as_str().to_string(),
            step: "component".to_string(),
            message: format!(
                "Component '{}' is missing; installing automatically...",
                id.display_name()
            ),
            progress: None,
            downloaded: None,
            total: None,
        });
    }
    install_component(client, paths, config, id, sink).await?;
    Ok(())
}

/// Ensure the Python runtime required by `version` and `uv` are installed,
/// automatically installing any missing components.
pub async fn ensure_components_for_version(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    version: &str,
    sink: Option<&dyn EventSink>,
) -> Result<()> {
    for id in [runtime_for_version(version).component_id(), ComponentId::UV] {
        ensure_component_installed(client, paths, config, id, sink).await?;
    }
    Ok(())
}

/// Uninstall a component by id, dispatching to the appropriate sub-module.
pub fn uninstall_component(paths: &Paths, id: ComponentId) -> Result<String> {
    log::info!("Uninstalling component {:?}", id);
    let result = match id {
        ComponentId::Python => PythonRuntime::Py312.uninstall(paths),
        ComponentId::PythonCompat => PythonRuntime::Py310.uninstall(paths),
        ComponentId::Nodejs => nodejs::uninstall_nodejs(paths),
        ComponentId::UV => uv::uninstall_uv(paths),
    };

    match &result {
        Ok(msg) => log::info!("Component {:?} uninstalled: {}", id, msg),
        Err(e) => log::error!("Failed to uninstall component {:?}: {}", id, e),
    }

    result
}

/// Reinstall a component by id, dispatching to the appropriate sub-module.
pub async fn reinstall_component(
    client: &Client,
    paths: &Paths,
    config: &AppConfig,
    id: ComponentId,
    sink: Option<&dyn EventSink>,
) -> Result<String> {
    match id {
        ComponentId::Python => {
            PythonRuntime::Py312
                .reinstall(client, paths, config, sink)
                .await
        }
        ComponentId::PythonCompat => {
            PythonRuntime::Py310
                .reinstall(client, paths, config, sink)
                .await
        }
        ComponentId::Nodejs => nodejs::reinstall_nodejs(client, paths, config, sink).await,
        ComponentId::UV => uv::reinstall_uv(client, paths, config, sink).await,
    }
}

/// Build the PATH environment variable for an instance.
///
/// Order: venv_bin → uv dir → nodejs shim dir → (optional) system PATH
pub fn build_instance_path(
    paths: &Paths,
    venv_python: &Path,
    ignore_external_path: bool,
) -> Result<OsString> {
    let venv_bin = venv_python
        .parent()
        .ok_or_else(|| AppError::io("Invalid venv python path"))?;

    let mut path_entries = vec![venv_bin.to_path_buf()];

    // Make uv/uvx directly invokable by child processes.
    if is_uv_installed(paths) {
        path_entries.push(paths.component_dir("uv"));
    }

    // If Node.js component is installed, add the shim directory only.
    // The shims themselves prepend the real node/npm bin dirs internally.
    let nodejs_dir = paths.component_dir("nodejs");
    if get_node_exe_path(&nodejs_dir).exists() {
        path_entries.push(get_nodejs_shim_dir(paths));
    }

    if !ignore_external_path {
        // Append system PATH (filtering duplicates)
        if let Some(existing) = env::var_os("PATH") {
            let extra: Vec<_> = env::split_paths(&existing)
                .filter(|p| !path_entries.contains(p))
                .collect();
            path_entries.extend(extra);
        }
    }

    env::join_paths(path_entries)
        .map_err(|e| AppError::io(format!("Failed to build instance PATH: {}", e)))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {

    use super::{
        ComponentId, build_components_snapshot, build_instance_path, get_nodejs_shim_dir,
        is_component_installed, uninstall_component,
    };

    use crate::paths::{
        Paths, get_node_exe_path, get_uv_exe_path, get_uvx_exe_path, get_venv_python,
    };

    #[test]
    fn snapshot_and_install_status_follow_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        let snapshot = build_components_snapshot(&paths);
        assert_eq!(snapshot.components.len(), 4);
        assert!(snapshot.components.iter().all(|c| !c.installed));

        let uv_exe = get_uv_exe_path(&paths.component_dir("uv"));
        let uvx_exe = get_uvx_exe_path(&paths.component_dir("uv"));
        std::fs::create_dir_all(uv_exe.parent().expect("uv parent")).expect("create uv dir");
        std::fs::write(&uv_exe, b"uv").expect("write uv");
        std::fs::write(&uvx_exe, b"uvx").expect("write uvx");
        assert!(is_component_installed(&paths, ComponentId::UV));

        let node_dir = paths.component_dir("nodejs");
        let node_exe = get_node_exe_path(&node_dir);
        std::fs::create_dir_all(node_exe.parent().expect("node parent")).expect("create node dir");
        std::fs::write(&node_exe, b"node").expect("write node");
        assert!(is_component_installed(&paths, ComponentId::Nodejs));

        let snapshot = build_components_snapshot(&paths);
        assert!(
            snapshot
                .components
                .iter()
                .any(|c| c.id == "uv" && c.installed)
        );
        assert!(
            snapshot
                .components
                .iter()
                .any(|c| c.id == "nodejs" && c.installed)
        );
        assert!(
            snapshot
                .components
                .iter()
                .any(|c| c.id == "python" && !c.installed)
        );
    }

    #[test]
    fn instance_path_orders_venv_uv_shims() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        let venv_python = get_venv_python(&paths.instance_venv_dir("default"));
        let joined = build_instance_path(&paths, &venv_python, true).expect("join paths");
        let entries: Vec<_> = std::env::split_paths(&joined).collect();
        assert_eq!(
            entries,
            vec![venv_python.parent().expect("parent").to_path_buf()]
        );

        let uv_exe = get_uv_exe_path(&paths.component_dir("uv"));
        let uvx_exe = get_uvx_exe_path(&paths.component_dir("uv"));
        let node_exe = get_node_exe_path(&paths.component_dir("nodejs"));
        std::fs::create_dir_all(uv_exe.parent().expect("uv parent")).expect("create uv dir");
        std::fs::create_dir_all(node_exe.parent().expect("node parent")).expect("create node dir");
        std::fs::write(&uv_exe, b"uv").expect("write uv");
        std::fs::write(&uvx_exe, b"uvx").expect("write uvx");
        std::fs::write(&node_exe, b"node").expect("write node");

        let joined = build_instance_path(&paths, &venv_python, true).expect("join paths");
        let entries: Vec<_> = std::env::split_paths(&joined).collect();
        assert_eq!(
            entries,
            vec![
                venv_python.parent().expect("parent").to_path_buf(),
                paths.component_dir("uv"),
                get_nodejs_shim_dir(&paths),
            ]
        );
    }

    #[tokio::test]
    async fn uninstall_component_is_safe_inside_tokio_runtime() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        let msg = uninstall_component(&paths, ComponentId::PythonCompat).expect("uninstall");
        assert!(msg.contains("未安装"));

        let msg = uninstall_component(&paths, ComponentId::Nodejs).expect("uninstall nodejs");
        assert!(msg.contains("未安装"));

        let msg = uninstall_component(&paths, ComponentId::UV).expect("uninstall uv");
        assert!(msg.contains("未安装"));
    }
}
