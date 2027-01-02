//! Generate shim scripts that wrap node/npm/npx with the correct environment variables.
//!
//! On Unix, generates `#!/bin/sh` scripts.
//! On Windows, generates `.cmd` and `.ps1` scripts.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
use crate::paths::{
    Paths, get_node_bin_dir, get_node_exe_path, get_npm_exe_path, get_npm_prefix_bin_dir,
    get_npm_prefix_modules_dir, get_npx_exe_path,
};

use super::nodejs::is_nodejs_installed;

/// Tools for which shims are generated.
const SHIM_TOOLS: &[&str] = &["node", "npm", "npx"];

/// Get the Node.js shim scripts directory for the given data paths.
pub fn get_nodejs_shim_dir(paths: &Paths) -> PathBuf {
    paths.component_dir("nodejs").join("shims")
}

/// Generate shim scripts for node, npm, and npx with explicit environment variables.
///
/// Each shim exports `env_vars`, prepends the real node/npm bin directories to
/// `PATH`, then invokes the real binary. Returns `Ok(())` without writing
/// anything when Node.js is not installed.
pub fn generate_shims_with_env(paths: &Paths, env_vars: &[(OsString, OsString)]) -> Result<()> {
    if !is_nodejs_installed(paths) {
        return Ok(());
    }

    let shim_dir = get_nodejs_shim_dir(paths);
    std::fs::create_dir_all(&shim_dir)
        .map_err(|e| AppError::io(format!("Failed to create shim dir: {}", e)))?;

    let nodejs_dir = paths.component_dir("nodejs");
    let npm_prefix = &nodejs_dir;

    // Directories to prepend to PATH inside shims
    let modules_bin = get_npm_prefix_modules_dir(npm_prefix).join(".bin");
    let prefix_bin = get_npm_prefix_bin_dir(npm_prefix);
    let node_bin = get_node_bin_dir(&nodejs_dir);

    // Real binary paths
    let real_node = get_node_exe_path(&nodejs_dir);
    let real_npm = get_npm_exe_path(&nodejs_dir);
    let real_npx = get_npx_exe_path(&nodejs_dir);

    let real_bins: [&Path; 3] = [&real_node, &real_npm, &real_npx];

    for (tool, real_bin) in SHIM_TOOLS.iter().zip(real_bins.iter()) {
        generate_platform_shims(
            &shim_dir,
            tool,
            real_bin,
            env_vars,
            &modules_bin,
            &prefix_bin,
            &node_bin,
        )?;
    }

    Ok(())
}

fn dedup_paths_keep_order(paths: &[&Path]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if out.iter().any(|x| x.as_path() == *p) {
            continue;
        }
        out.push(p.to_path_buf());
    }
    out
}

fn generate_platform_shims(
    shim_dir: &Path,
    tool: &str,
    real_bin: &Path,
    env_vars: &[(OsString, OsString)],
    modules_bin: &Path,
    prefix_bin: &Path,
    node_bin: &Path,
) -> Result<()> {
    let path_dirs = dedup_paths_keep_order(&[modules_bin, prefix_bin, node_bin]);

    #[cfg(not(target_os = "windows"))]
    {
        generate_sh_shim(shim_dir, tool, real_bin, env_vars, &path_dirs)?;
    }

    #[cfg(target_os = "windows")]
    {
        generate_cmd_shim(shim_dir, tool, real_bin, env_vars, &path_dirs)?;
        generate_ps1_shim(shim_dir, tool, real_bin, env_vars, &path_dirs)?;
    }

    Ok(())
}

// ── Unix: sh shim ──────────────────────────────────────────────────────────

#[cfg(not(target_os = "windows"))]
fn generate_sh_shim(
    shim_dir: &Path,
    tool: &str,
    real_bin: &Path,
    env_vars: &[(OsString, OsString)],
    path_dirs: &[PathBuf],
) -> Result<()> {
    use std::os::unix::ffi::OsStrExt as _;

    let mut script = String::from("#!/bin/sh\n");

    // Export environment variables
    for (key, val) in env_vars {
        let key_str = String::from_utf8_lossy(key.as_bytes());
        let val_str = String::from_utf8_lossy(val.as_bytes());
        script.push_str(&format!(
            "export {}='{}'\n",
            key_str,
            shell_escape(&val_str)
        ));
    }

    // Prepend PATH
    script.push_str("export PATH=");
    for (i, dir) in path_dirs.iter().enumerate() {
        if i > 0 {
            script.push(':');
        }
        script.push('\'');
        script.push_str(&shell_escape(&dir.display().to_string()));
        script.push('\'');
    }
    script.push_str(":\"$PATH\"\n");

    // exec real binary
    script.push_str(&format!(
        "exec '{}' \"$@\"\n",
        shell_escape(&real_bin.display().to_string()),
    ));

    let path = shim_dir.join(tool);
    std::fs::write(&path, &script)
        .map_err(|e| AppError::io(format!("Failed to write shim {}: {}", path.display(), e)))?;

    // chmod +x
    set_executable(&path)?;

    Ok(())
}

// ── Windows: cmd shim ──────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
fn generate_cmd_shim(
    shim_dir: &Path,
    tool: &str,
    real_bin: &Path,
    env_vars: &[(OsString, OsString)],
    path_dirs: &[PathBuf],
) -> Result<()> {
    let mut script = String::from("@echo off\r\n");

    for (key, val) in env_vars {
        let key_str = key.to_string_lossy();
        let val_str = val.to_string_lossy();
        script.push_str(&format!("set \"{}={}\"\r\n", key_str, val_str));
    }

    let mut path_prefix = String::new();
    for (i, dir) in path_dirs.iter().enumerate() {
        if i > 0 {
            path_prefix.push(';');
        }
        path_prefix.push_str(&dir.display().to_string());
    }
    script.push_str(&format!("set \"PATH={};%PATH%\"\r\n", path_prefix));

    script.push_str(&format!("\"{}\" %*\r\n", real_bin.display()));

    let path = shim_dir.join(format!("{}.cmd", tool));
    std::fs::write(&path, &script)
        .map_err(|e| AppError::io(format!("Failed to write shim {}: {}", path.display(), e)))?;

    Ok(())
}

// ── Windows: ps1 shim ──────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
fn generate_ps1_shim(
    shim_dir: &Path,
    tool: &str,
    real_bin: &Path,
    env_vars: &[(OsString, OsString)],
    path_dirs: &[PathBuf],
) -> Result<()> {
    let mut script = String::new();

    for (key, val) in env_vars {
        let key_str = key.to_string_lossy();
        let val_str = val.to_string_lossy();
        script.push_str(&format!(
            "$env:{} = '{}'\r\n",
            key_str,
            val_str.replace('\'', "''")
        ));
    }

    let mut path_prefix = String::new();
    for (i, dir) in path_dirs.iter().enumerate() {
        if i > 0 {
            path_prefix.push(';');
        }
        path_prefix.push_str(&dir.display().to_string());
    }
    // Keep a trailing ';' so the concatenation is always well-formed.
    script.push_str(&format!("$env:PATH = '{};' + $env:PATH\r\n", path_prefix));

    script.push_str(&format!(
        "& '{}' @args\r\n",
        real_bin.display().to_string().replace('\'', "''")
    ));

    let path = shim_dir.join(format!("{}.ps1", tool));
    std::fs::write(&path, &script)
        .map_err(|e| AppError::io(format!("Failed to write shim {}: {}", path.display(), e)))?;

    Ok(())
}

// ── Helpers ────────────────────────────────────────────────────────────────

#[cfg(not(target_os = "windows"))]
fn shell_escape(s: &str) -> String {
    s.replace('\'', "'\\''")
}

#[cfg(not(target_os = "windows"))]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = std::fs::metadata(path)
        .map_err(|e| AppError::io(format!("Failed to read permissions for {:?}: {}", path, e)))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)
        .map_err(|e| AppError::io(format!("Failed to set permissions for {:?}: {}", path, e)))?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::{dedup_paths_keep_order, generate_shims_with_env, get_nodejs_shim_dir};
    use crate::config::AppConfig;
    use crate::paths::{Paths, get_node_exe_path};
    use std::path::Path;

    #[test]
    fn dedup_keeps_first_occurrence_order() {
        let a = Path::new("/a");
        let b = Path::new("/b");
        let deduped = dedup_paths_keep_order(&[a, b, a]);
        assert_eq!(deduped, vec![a.to_path_buf(), b.to_path_buf()]);
    }

    #[test]
    fn generate_shims_with_env_is_noop_without_nodejs_and_writes_shims_when_installed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");
        let config = AppConfig::default();

        generate_shims_with_env(
            &paths,
            &crate::component::build_nodejs_env_vars(&paths, &config),
        )
        .expect("noop when nodejs missing");
        assert!(!get_nodejs_shim_dir(&paths).exists());

        let node_dir = paths.component_dir("nodejs");
        std::fs::create_dir_all(&node_dir).expect("create node dir");
        let node_exe = get_node_exe_path(&node_dir);
        if let Some(parent) = node_exe.parent() {
            std::fs::create_dir_all(parent).expect("create bin dir");
        }
        std::fs::write(&node_exe, b"node").expect("write fake node");

        generate_shims_with_env(
            &paths,
            &crate::component::build_nodejs_env_vars(&paths, &config),
        )
        .expect("generate shims");
        let shim_dir = get_nodejs_shim_dir(&paths);

        #[cfg(target_os = "windows")]
        for (tool, real_name) in [("node", "node.exe"), ("npm", "npm.cmd"), ("npx", "npx.cmd")] {
            let cmd_shim = shim_dir.join(format!("{tool}.cmd"));
            let ps1_shim = shim_dir.join(format!("{tool}.ps1"));
            assert!(cmd_shim.is_file());
            assert!(ps1_shim.is_file());
            let content = std::fs::read_to_string(cmd_shim).expect("read cmd shim");
            assert!(content.contains("NPM_CONFIG_PREFIX"));
            assert!(content.contains(real_name));
        }

        #[cfg(not(target_os = "windows"))]
        for tool in ["node", "npm", "npx"] {
            use std::os::unix::fs::PermissionsExt as _;
            let shim = shim_dir.join(tool);
            assert!(shim.is_file());
            let content = std::fs::read_to_string(&shim).expect("read sh shim");
            assert!(content.starts_with("#!/bin/sh\n"));
            assert!(content.contains("export NPM_CONFIG_PREFIX="));
            assert!(content.contains(&format!(
                "exec '{}'",
                node_exe.parent().expect("bin").join(tool).display()
            )));
            let mode = std::fs::metadata(&shim)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }
}
