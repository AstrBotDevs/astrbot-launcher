//! Launch preparation: turns an instance ID into a self-contained [`LaunchSpec`].
//! Runs exclusively on the CLI side before asking the daemon to start a process.

use std::ffi::OsString;
use std::fs;

use crate::component;
use crate::config::AppManifest;
use crate::context::AppContext;
use crate::error::{AppError, Result};
use crate::instance::crud::{is_dashboard_enabled, normalize_instance_host};
use crate::instance::deploy::{deploy_instance, emit_progress};
use crate::instance::webui_session::check_desktop_session_eligibility;
use crate::network;
use crate::paths::get_venv_python;
use crate::proc;
use crate::progress::EventSink;

use super::spec::{
    DEFAULT_DESKTOP_VALIDATION_FAILURE_MARKERS, DEFAULT_STARTUP_MARKERS, LaunchSpec,
};

/// Resolve the runtime port as late as possible: verify a configured fixed
/// port is free (third-party conflicts are still rejected) or allocate an
/// ephemeral one, then sync `DASHBOARD_PORT` in the prepared environment.
///
/// Restarts call this only after the old process has exited, so the port the
/// instance itself was legitimately listening on is never flagged occupied.
pub async fn finalize_runtime_port(spec: &mut LaunchSpec) -> Result<()> {
    let resolved = if spec.port > 0 {
        proc::check_port_available(&spec.host, spec.port).await?;
        spec.port
    } else {
        proc::find_available_port(&spec.host)?
    };
    spec.port = resolved;
    for (key, value) in spec.env.iter_mut() {
        if key == "DASHBOARD_PORT" {
            *value = resolved.to_string().into();
        }
    }
    Ok(())
}

pub(crate) fn validate_launch_config(
    spec: &LaunchSpec,
    config: &crate::config::InstanceConfig,
) -> Result<()> {
    let port_matches = spec.configured_port == config.port;
    // A freshly ensured built-in carries an empty version until its first
    // start resolves one; only a *different* non-empty version is a conflict.
    let version_conflicts =
        !spec.instance_version.is_empty() && spec.instance_version != config.version;
    if !port_matches
        || version_conflicts
        || spec.host != crate::instance::crud::normalize_instance_host(&config.host)
        || spec.instance_name != config.name
    {
        return Err(AppError::instance_busy(
            &spec.instance_id,
            "Instance configuration changed during launch. Retry with the current settings.",
        ));
    }
    Ok(())
}

/// Generate a 64-hex-char secret (256 bits of entropy; >= 32 chars required by AstrBot core).
fn generate_desktop_session_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub async fn prepare_launch_spec(
    ctx: &AppContext,
    instance_id: &str,
    sink: &dyn EventSink,
    run_deploy: bool,
) -> Result<LaunchSpec> {
    crate::config::validate_instance_id(instance_id)?;

    if run_deploy {
        deploy_instance(ctx, instance_id, sink).await?;
    }

    let manifest = AppManifest::load(&ctx.paths)?;
    let instance_config = manifest
        .instances
        .get(instance_id)
        .ok_or_else(|| AppError::instance_not_found(instance_id))?;

    let dashboard_enabled = is_dashboard_enabled(&ctx.paths, instance_id);
    emit_progress(sink, instance_id, "start", "Preparing instance launch...");

    let core_dir = ctx.paths.instance_core_dir(instance_id);
    let venv_dir = ctx.paths.instance_venv_dir(instance_id);
    let venv_python = get_venv_python(&venv_dir);
    if !venv_python.exists() {
        return Err(AppError::process(format!(
            "Virtual environment python not found at {}. Run 'astr instance repair {instance_id}'.",
            venv_python.display()
        )));
    }

    let main_py = core_dir.join("main.py");
    if !main_py.exists() {
        return Err(AppError::process(format!(
            "Core entrypoint not found at {}",
            main_py.display()
        )));
    }

    let host = normalize_instance_host(&instance_config.host);
    // Static preparation stops at the configured port. The runtime resource
    // check (availability / ephemeral allocation) lives in
    // [`finalize_runtime_port`] so restarts can run it *after* the previous
    // process has stopped — otherwise a fixed port held by the instance
    // itself trips PortOccupied and restart can never succeed.
    let port = instance_config.port;

    let default_index = network::default_index(&ctx.config);
    let proxy_env_vars = match network::proxy_env_vars(&ctx.config) {
        Ok(vars) => vars,
        Err(e) => {
            log::warn!(
                "Failed to prepare proxy env for instance startup, fallback to no proxy: {}",
                e
            );
            Vec::new()
        }
    };
    let nodejs_env_vars = component::build_nodejs_env_vars(&ctx.paths, &ctx.config);
    if !nodejs_env_vars.is_empty() {
        component::generate_shims_with_env(&ctx.paths, &nodejs_env_vars)?;
    }

    let new_path =
        component::build_instance_path(&ctx.paths, &venv_python, ctx.config.ignore_external_path)?;
    let uv_cache_dir = ctx.paths.uv_cache_dir();
    fs::create_dir_all(&uv_cache_dir)
        .map_err(|e| AppError::io(format!("Failed to create uv cache dir: {e}")))?;

    let mut env: Vec<(OsString, OsString)> = vec![
        ("ASTRBOT_LAUNCHER".into(), "1".into()),
        ("DASHBOARD_HOST".into(), host.clone().into()),
        ("DASHBOARD_PORT".into(), port.to_string().into()),
        ("PYTHONUNBUFFERED".into(), "1".into()),
        ("PYTHONIOENCODING".into(), "utf-8".into()),
        ("VIRTUAL_ENV".into(), venv_dir.as_os_str().to_os_string()),
        ("PATH".into(), new_path),
        ("UV_NO_CONFIG".into(), "1".into()),
        ("UV_NO_MANAGED_PYTHON".into(), "1".into()),
        ("UV_PYTHON_DOWNLOADS".into(), "never".into()),
        ("UV_PYTHON".into(), venv_python.as_os_str().to_os_string()),
        (
            "UV_CACHE_DIR".into(),
            uv_cache_dir.as_os_str().to_os_string(),
        ),
        ("UV_DEFAULT_INDEX".into(), default_index.into()),
    ];
    env.extend(nodejs_env_vars);
    env.extend(proxy_env_vars);

    let desktop_session_secret =
        check_desktop_session_eligibility(&core_dir, &host, dashboard_enabled)
            .then(generate_desktop_session_secret);

    // Windows venv python.exe may re-exec or spawn the base runtime python.exe;
    // allow both when validating PIDs and rediscovering self-restarted Core.
    let mut allowed_executables = vec![venv_python.clone()];
    if let Ok((runtime, base_python)) =
        component::get_python_for_version(&ctx.paths, &instance_config.version)
    {
        let _ = runtime;
        if !allowed_executables.contains(&base_python) {
            allowed_executables.push(base_python);
        }
    }

    Ok(LaunchSpec {
        instance_id: instance_id.to_string(),
        configured_port: instance_config.port,
        instance_version: instance_config.version.clone(),
        instance_name: instance_config.name.clone(),
        program: venv_python,
        args: vec!["main.py".into()],
        cwd: core_dir,
        env,
        env_remove: vec!["PYTHONHOME".into(), "PYTHONPATH".into()],
        clear_proxy_env: true,
        allowed_executables,
        host,
        port,
        dashboard_enabled,
        log_dir: ctx.paths.instance_logs_dir(instance_id),
        log_max_bytes: ctx.config.log_max_bytes,
        log_keep_files: ctx.config.log_keep_files,
        startup_timeout_secs: ctx.config.startup_timeout_secs,
        shutdown_timeout_secs: ctx.config.shutdown_timeout_secs,
        startup_markers: DEFAULT_STARTUP_MARKERS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        desktop_session_secret,
        desktop_validation_failure_markers: DEFAULT_DESKTOP_VALIDATION_FAILURE_MARKERS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        ctrlc_helper_exe: Some(ctx.launcher.exe().to_path_buf()),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[tokio::test]
    async fn launch_spec_isolates_python_uv_and_node_and_matches_core_logs() {
        use crate::paths::{Paths, get_node_exe_path};
        use crate::runtime::spec::matches_marker;
        use std::ffi::OsStr;
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(tmp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("dirs");
        let node = paths.component_dir("nodejs");
        let venv = paths.instance_venv_dir("default");
        for path in [
            get_node_exe_path(&node),
            get_venv_python(&venv),
            paths.instance_core_dir("default").join("main.py"),
        ] {
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, b"").expect("fixture");
        }
        let manifest: AppManifest =
            serde_json::from_str(r#"{"instances":{"default":{"name":"demo","version":"1"}}}"#)
                .expect("manifest");
        manifest.save_locked(&paths).expect("save");
        let config = crate::config::AppConfig {
            ignore_external_path: true,
            mainland_acceleration: true,
            ..Default::default()
        };
        let ctx = AppContext::with_paths(
            paths,
            config,
            std::sync::Arc::new(crate::progress::NullSink),
        )
        .expect("context");
        let spec = prepare_launch_spec(&ctx, "default", ctx.sink(), false)
            .await
            .expect("prepare");
        let cmd = spec.command(None);
        let get = |key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == OsStr::new(key))
                .and_then(|(_, v)| v)
        };
        for key in [
            "PYTHONHOME",
            "PYTHONPATH",
            "ASTRBOT_DESKTOP_MANAGED",
            "ASTRBOT_DESKTOP_SESSION_SECRET",
        ] {
            assert!(cmd.get_envs().any(|(k, v)| k == key && v.is_none()));
        }
        assert!(spec.clear_proxy_env);
        assert_eq!(get("VIRTUAL_ENV"), Some(venv.as_os_str()));
        assert_eq!(get("NPM_CONFIG_PREFIX"), Some(node.as_os_str()));
        for (key, value) in [
            ("UV_NO_CONFIG", "1"),
            ("UV_NO_MANAGED_PYTHON", "1"),
            ("UV_PYTHON_DOWNLOADS", "never"),
        ] {
            assert_eq!(get(key), Some(OsStr::new(value)));
        }
        let shims = component::get_nodejs_shim_dir(&ctx.paths);
        if cfg!(windows) {
            assert!(shims.join("node.cmd").exists() && shims.join("node.ps1").exists());
        } else {
            assert!(shims.join("node").exists());
        }
        for line in [
            "[CRITICAL] Prepared dashboard files are not compatible with the running core: /data/dist.",
            "[WARNING] Dashboard file validation failed, so WebUI features will be unavailable.",
        ] {
            assert!(matches_marker(
                line,
                &spec.desktop_validation_failure_markers
            ));
            assert!(!matches_marker(line, &spec.startup_markers));
        }
        assert!(matches_marker(
            "[INFO] AstrBot started.",
            &spec.startup_markers
        ));
        assert!(!matches_marker(
            "[INFO] AstrBot started.",
            &spec.desktop_validation_failure_markers
        ));
    }

    fn test_spec(host: &str, port: u16) -> LaunchSpec {
        LaunchSpec {
            instance_id: "inst-1".to_string(),
            configured_port: port,
            instance_version: "1".into(),
            instance_name: "demo".to_string(),
            program: PathBuf::from("python"),
            args: vec!["main.py".into()],
            cwd: PathBuf::from("."),
            env: vec![
                ("DASHBOARD_HOST".into(), host.to_string().into()),
                ("DASHBOARD_PORT".into(), port.to_string().into()),
            ],
            env_remove: Vec::new(),
            clear_proxy_env: true,
            allowed_executables: Vec::new(),
            host: host.to_string(),
            port,
            dashboard_enabled: true,
            log_dir: PathBuf::from("."),
            log_max_bytes: 1024,
            log_keep_files: 2,
            startup_timeout_secs: 60,
            shutdown_timeout_secs: 15,
            startup_markers: Vec::new(),
            desktop_session_secret: None,
            desktop_validation_failure_markers: Vec::new(),
            ctrlc_helper_exe: None,
        }
    }

    #[test]
    fn desktop_fallback_overrides_flags_in_legacy_launch_environments() {
        let mut spec = test_spec("127.0.0.1", 6185);
        spec.env
            .push(("ASTRBOT_DESKTOP_MANAGED".into(), "1".into()));
        spec.env
            .push(("ASTRBOT_DESKTOP_SESSION_SECRET".into(), "old".into()));
        let managed = spec.command(Some("current"));
        assert!(
            managed
                .get_envs()
                .any(|(k, v)| k == "ASTRBOT_DESKTOP_SESSION_SECRET"
                    && v == Some(std::ffi::OsStr::new("current")))
        );
        let fallback = spec.command(None);
        for key in ["ASTRBOT_DESKTOP_MANAGED", "ASTRBOT_DESKTOP_SESSION_SECRET"] {
            assert!(fallback.get_envs().any(|(k, v)| k == key && v.is_none()));
        }
    }

    #[test]
    fn launch_rejects_stale_settings_but_accepts_an_allocated_port() {
        let mut spec = test_spec("127.0.0.1", 0);
        spec.port = 6185;
        let mut config: crate::config::InstanceConfig =
            serde_json::from_str(r#"{"name":"demo","version":"1","host":"127.0.0.1"}"#)
                .expect("config");
        assert!(validate_launch_config(&spec, &config).is_ok());
        config.port = 6185;
        assert!(validate_launch_config(&spec, &config).is_err());
        config.port = 0;
        config.host = "0.0.0.0".into();
        assert!(validate_launch_config(&spec, &config).is_err());
        config.host = spec.host.clone();
        config.version = "2".into();
        assert!(validate_launch_config(&spec, &config).is_err());
    }

    fn dashboard_port(spec: &LaunchSpec) -> Option<String> {
        spec.env
            .iter()
            .find(|(k, _)| k == "DASHBOARD_PORT")
            .map(|(_, v)| v.to_string_lossy().into_owned())
    }

    #[tokio::test]
    async fn finalize_rejects_occupied_fixed_port() {
        // Regression: a restart re-checks the port only AFTER the previous
        // process exited; a third-party holder must still be rejected.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let occupied = listener.local_addr().expect("addr").port();

        let mut spec = test_spec("127.0.0.1", occupied);
        let err = finalize_runtime_port(&mut spec)
            .await
            .expect_err("occupied fixed port must be rejected");
        assert!(
            err.to_string().contains(&occupied.to_string()),
            "error should name the occupied port: {err}"
        );
    }

    #[tokio::test]
    async fn finalize_keeps_free_fixed_port_and_syncs_env() {
        let mut spec = test_spec("127.0.0.1", 0);
        // Ask for an ephemeral allocation first to learn a guaranteed-free port.
        finalize_runtime_port(&mut spec).await.expect("finalize");
        let free_port = spec.port;
        assert!(free_port > 0);

        let mut fixed = test_spec("127.0.0.1", free_port);
        finalize_runtime_port(&mut fixed).await.expect("finalize");
        assert_eq!(fixed.port, free_port);
        assert_eq!(
            dashboard_port(&fixed).as_deref(),
            Some(free_port.to_string().as_str())
        );
    }

    #[tokio::test]
    async fn finalize_allocates_ephemeral_port_and_patches_dashboard_env() {
        let mut spec = test_spec("127.0.0.1", 0);
        finalize_runtime_port(&mut spec).await.expect("finalize");

        assert!(spec.port > 0, "an ephemeral port must be allocated");
        assert_eq!(
            dashboard_port(&spec).as_deref(),
            Some(spec.port.to_string().as_str()),
            "DASHBOARD_PORT must follow the resolved runtime port"
        );
        assert!(
            proc::find_pids_listening_on_port(spec.port, &[]).is_empty(),
            "the allocated port must actually be free"
        );
    }
}
