//! Isolated tooling for Python SDK plugins. Only the Runner executes project code.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::Value;
use tokio::process::Command;

use crate::component::PythonRuntime;
use crate::config::AppConfig;
use crate::context::AppContext;
use crate::error::{AppError, Result};
use crate::network::{default_index, proxy::apply_proxy_env, proxy_env_vars};
use crate::paths::{Paths, get_uv_exe_path};

pub const SDK: &str = "astrbot-plugin-sdk==0.0.1a1";
pub const TOKEN: &str = "ASTRBOT_RUNNER_TOKEN";

// SDK #52 adds listener support but shares the 0.0.1a1 version with the older
// PyPI wheel. Pin the source for development only until the next SDK release.
// The project manifest and packaged dependencies stay portable.
const LISTENER_SDK: &str = concat!(
    "astrbot-plugin-sdk @ https://github.com/AstrBotDevs/astrbot-plugin-sdk/archive/",
    "f8a94977bbe2765206d8f6a755359901529185e1.tar.gz",
    "#sha256=e43b612339d4a9aefe7f4e864bf44f7f24b518c599284e0f001f27d0c7f1004c"
);

pub fn project_root(project: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = project {
        if !path.is_dir() {
            return Err(AppError::config(format!(
                "Not a project directory: {}",
                path.display()
            )));
        }
        return Ok(path.canonicalize()?);
    }
    let cwd = std::env::current_dir()?;
    for path in cwd.ancestors() {
        for filename in ["metadata.yaml", "metadata.yml"] {
            match path.join(filename).symlink_metadata() {
                Ok(_) => return Ok(path.canonicalize()?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    Err(AppError::config(
        "No metadata.yaml found. Pass --project <directory> or run 'astr dev plugin init'.",
    ))
}

fn uv(paths: &Paths, config: &AppConfig, root: &Path) -> Result<Command> {
    // An activated plugin venv may have placed its own Python and uv on PATH.
    // Exclude project-controlled search paths even when launched from a subdirectory.
    let path = std::env::var_os("PATH").unwrap_or_default();
    let search: Vec<_> = std::env::split_paths(&path)
        .filter(|dir| {
            dir.is_absolute()
                && !dir.starts_with(root)
                && dir.canonicalize().is_ok_and(|real| !real.starts_with(root))
        })
        .collect();
    let managed = get_uv_exe_path(&paths.component_dir("uv"));
    let exe = if managed.is_file() {
        managed
    } else {
        search
            .iter()
            .map(|dir| get_uv_exe_path(dir))
            .find(|exe| exe.is_file())
            .ok_or_else(|| {
                AppError::python(
                    "uv is required. Run 'astr component install uv' or install uv on PATH.",
                )
            })?
    };
    let mut cmd = Command::new(exe);
    apply_proxy_env(&mut cmd, &proxy_env_vars(config)?);
    cmd.env("UV_DEFAULT_INDEX", default_index(config))
        .env(
            "PATH",
            std::env::join_paths(search).map_err(|e| AppError::config(e.to_string()))?,
        )
        .args(["--no-config", "--no-progress"])
        .env_remove(TOKEN)
        .env_remove("VIRTUAL_ENV")
        .env_remove("CONDA_PREFIX")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
        .env_remove("UV_PROJECT_ENVIRONMENT")
        .env_remove("UV_ENV_FILE")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    Ok(cmd)
}

fn interpreter(paths: &Paths) -> OsString {
    let managed = PythonRuntime::Py312.python_exe(paths);
    if managed.is_file() {
        managed.into_os_string()
    } else {
        ">=3.12".into()
    }
}

async fn execute(cmd: &mut Command, operation: &str) -> Result<Vec<u8>> {
    let output = cmd
        .output()
        .await
        .map_err(|e| AppError::python(format!("{operation}: {e}")))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::python(format!(
            "{operation} failed ({}): {}",
            output.status,
            detail.trim()
        )));
    }
    Ok(output.stdout)
}

pub struct Package<'a> {
    pub out_dir: &'a Path,
    pub dry_run: bool,
    pub force: bool,
}

// Keep imports and uv configuration isolated from the project, including
// when clients start the server from an activated plugin environment.
fn sdk_tool(paths: &Paths, config: &AppConfig, root: &Path, tool: &Path) -> Result<Command> {
    std::fs::write(tool.join("check.py"), include_str!("check.py"))?;
    let mut cmd = uv(paths, config, root)?;
    cmd.current_dir(tool)
        .args(["run", "--no-project", "--isolated", "--python"])
        .arg(interpreter(paths))
        .args(["--with", SDK]);
    Ok(cmd)
}

const PYTHON: [&str; 5] = ["python", "-I", "-B", "-X", "utf8"];

/// Run a single-project language server. Only LSP frames may go to stdout.
pub async fn language_server(paths: &Paths, root: &Path) -> Result<i32> {
    let tool = tempfile::tempdir()?;
    std::fs::write(tool.path().join("lsp.py"), include_str!("lsp.py"))?;
    std::fs::write(tool.path().join("handlers.py"), include_str!("handlers.py"))?;
    let status = sdk_tool(paths, &AppConfig::load(paths)?, root, tool.path())?
        .args(["--quiet", "--with", "pygls==2.1.1"])
        .args(PYTHON)
        .arg("lsp.py")
        .arg(root)
        .stdin(Stdio::inherit())
        .status()
        .await?;
    Ok(status.code().unwrap_or(1))
}

/// Use the same embedded checker before running, while planning a package and
/// when verifying the actual archive. The temporary directory has no project
/// imports, venv, .python-version, or local uv configuration.
pub async fn inspect(
    ctx: &AppContext,
    root: &Path,
    strict: bool,
    package: Option<Package<'_>>,
) -> Result<Value> {
    let tool = tempfile::tempdir()?;
    std::fs::write(tool.path().join("pack.py"), include_str!("pack.py"))?;
    std::fs::write(
        tool.path().join("inspect_plugin.py"),
        include_str!("inspect_plugin.py"),
    )?;
    let mut cmd = sdk_tool(&ctx.paths, &ctx.config, root, tool.path())?;
    cmd.args(PYTHON).arg("inspect_plugin.py").arg(root);
    if strict {
        cmd.arg("--strict");
    }
    if let Some(options) = package {
        cmd.arg("--out-dir").arg(root.join(options.out_dir));
        if options.dry_run {
            cmd.arg("--dry-run");
        }
        if options.force {
            cmd.arg("--force");
        }
    }
    let data = execute(&mut cmd, "SDK checker (requires Python 3.12+ and uv)").await?;
    let report: Value = serde_json::from_slice(&data)
        .map_err(|e| AppError::python(format!("Invalid SDK checker response: {e}")))?;
    if let Some(message) = report["io_error"].as_str() {
        return Err(AppError::io(message));
    }
    if !report["ok"].is_boolean() || !report["diagnostics"].is_array() {
        return Err(AppError::python("Incomplete SDK checker response"));
    }
    Ok(report)
}

/// Keep plugin dependencies out of both Core's environment and the checker's.
/// A project lock serializes preparation; changing the inputs gives a fresh
/// environment, so removed packages cannot leak into the next run.
pub async fn prepare_runner(
    ctx: &AppContext,
    root: &Path,
    report: &Value,
    listen: bool,
) -> Result<PathBuf> {
    use crate::locking::FileLock;
    use crate::paths::get_venv_python;
    let paths = &ctx.paths;
    let mut deps: Vec<String> = serde_json::from_value(report["dependencies"].clone())?;
    if listen && report["custom_sdk"] != true {
        // uv resolves the pinned source alongside the declared SDK constraint.
        deps.push(LISTENER_SDK.to_owned());
    } else if report["has_sdk"] != true {
        deps.push(SDK.to_owned());
    }
    let python = interpreter(paths);
    let mut digest = blake3::Hasher::new();
    digest.update(root.as_os_str().as_encoded_bytes());
    digest.update(python.as_encoded_bytes());
    digest.update(&serde_json::to_vec(&deps)?);
    // Rebuild when a local wheel is replaced under the same filename.
    for wheel in report["wheel_paths"].as_array().into_iter().flatten() {
        if let Some(name) = wheel.as_str() {
            digest.update_reader(std::fs::File::open(root.join(name))?)?;
        }
    }
    let key = digest.finalize().to_hex();
    let _lock = FileLock::try_acquire(paths, &format!("plugin-env-{key}"))?;
    let venv = paths.root().join("dev/venvs").join(&key[..32]);
    let exe = get_venv_python(&venv);
    let ready = venv.join(".astr-ready");
    if ready.is_file() && exe.is_file() && verify_runner(&exe, listen).await.is_ok() {
        return Ok(exe);
    }
    if ready.exists() {
        std::fs::remove_file(&ready)?;
    }
    let tmp = tempfile::tempdir()?;
    let requirements = tmp.path().join("requirements.txt");
    std::fs::write(&requirements, deps.join("\n"))?;
    execute(
        uv(paths, &ctx.config, root)?
            .current_dir(tmp.path())
            .args(["venv", "--no-project", "--clear", "--python"])
            .arg(python)
            .arg(&venv),
        "Creating plugin virtual environment",
    )
    .await?;
    execute(
        uv(paths, &ctx.config, root)?
            .current_dir(root)
            .args(["pip", "install", "--python"])
            .arg(&exe)
            .arg("-r")
            .arg(requirements),
        "Installing plugin dependencies",
    )
    .await?;
    verify_runner(&exe, listen).await?;
    std::fs::write(ready, b"")?;
    Ok(exe)
}

async fn verify_runner(exe: &Path, listen: bool) -> Result<()> {
    let (probe, label) = if listen {
        (
            "from astrbot_plugin.runtime import listen_ws_plugin",
            "Checking SDK listener support (requires astrbot-plugin-sdk PR #52 or newer)",
        )
    } else {
        (
            "from astrbot_plugin.runtime.ws_runner import serve_ws_plugin",
            "Checking SDK Runner support",
        )
    };
    execute(
        Command::new(exe)
            .args([
                "-I",
                "-c",
                &format!("import sys; assert sys.version_info >= (3, 12); {probe}"),
            ])
            .env_remove(TOKEN)
            .kill_on_drop(true),
        label,
    )
    .await?;
    Ok(())
}
