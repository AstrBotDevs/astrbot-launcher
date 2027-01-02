use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, error::Error, fs, path::Path, path::PathBuf, process::Command};

fn main() -> Result<(), Box<dyn Error>> {
    build_astr_sidecar()?;
    move_locked_sidecar_aside()?;
    tauri_build::build();
    Ok(())
}

fn build_astr_sidecar() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=crates/astr-cli-lib/Cargo.toml");
    println!("cargo:rerun-if-changed=crates/astr-cli-lib/src");
    println!("cargo:rerun-if-changed=crates/astr-cli/Cargo.toml");
    println!("cargo:rerun-if-changed=crates/astr-cli/src");
    println!("cargo:rerun-if-changed=crates/astr-cli/templates/plugin");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("missing manifest dir")?);
    let target = env::var("TARGET")?;
    let profile = env::var("PROFILE")?;
    let is_release = profile == "release";

    let target_dir = manifest_dir.join("target").join("astr-sidecar");
    let mut cmd = Command::new(env::var_os("CARGO").ok_or("missing CARGO")?);
    cmd.current_dir(&manifest_dir).args([
        "build",
        "--no-default-features", // Launcher owns the sidecar, including upgrades.
        "--package",
        "astr-cli",
        "--bin",
        "astr",
        "--locked",
    ]);
    // Assemble profile/target flags in their own argv slots: the previous
    // layout inserted `--release` between `--target` and the triple, which
    // cargo parses as the triple itself and fails the whole build.
    match profile.as_str() {
        "debug" => {}
        "release" => {
            cmd.arg("--release");
        }
        custom => {
            cmd.arg("--profile").arg(custom);
        }
    }
    let status = cmd
        .arg("--target")
        .arg(&target)
        .arg("--target-dir")
        .arg(&target_dir)
        .status()?;
    if !status.success() {
        return Err(format!("failed to build astr sidecar for {target}: {status}").into());
    }

    let profile_dir = if is_release { "release" } else { "debug" };
    let bin_name = if env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        "astr.exe"
    } else {
        "astr"
    };
    let built = target_dir.join(&target).join(profile_dir).join(bin_name);
    let destination = manifest_dir.join("binaries").join(format!(
        "astr-{target}{}",
        if bin_name.ends_with(".exe") {
            ".exe"
        } else {
            ""
        }
    ));
    fs::create_dir_all(manifest_dir.join("binaries"))?;
    let bytes = fs::read(&built)
        .map_err(|e| format!("failed to read built astr sidecar {}: {e}", built.display()))?;
    copy_if_changed(&bytes, &destination)?;
    Ok(())
}

fn copy_if_changed(bytes: &[u8], destination: &Path) -> Result<(), Box<dyn Error>> {
    // Tauri watches the sidecar too; avoid triggering rebuilds when it is unchanged.
    if fs::read(destination).ok().as_deref() != Some(bytes) {
        fs::write(destination, bytes)?;
    }
    // `fs::write` creates the destination with 0644, stripping the executable
    // bit cargo gave the freshly built binary. Content-identical destinations
    // can also carry wrong permissions (e.g. restored from an archive), so
    // normalize the mode on Unix even when the bytes did not change.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(destination)?.permissions();
        if perms.mode() & 0o111 != 0o111 {
            perms.set_mode(0o755);
            fs::set_permissions(destination, perms)?;
        }
    }
    Ok(())
}

/// On Windows, a running daemon keeps `<profile>/astr.exe` locked against deletion,
/// which would panic `tauri_build::build()`. Windows allows renaming a running exe
/// on the same volume, so move it aside and sweep stale copies when possible.
fn move_locked_sidecar_aside() -> Result<(), Box<dyn Error>> {
    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    let Some(profile_dir) = out_dir.ancestors().nth(3) else {
        return Ok(());
    };
    let dest = profile_dir.join("astr.exe");
    if dest.exists() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let stale = profile_dir.join(format!("astr.stale-{stamp}.exe"));
        if let Err(err) = fs::rename(&dest, &stale) {
            println!(
                "cargo:warning=failed to move locked sidecar {} aside: {err}",
                dest.display()
            );
        }
    }
    if let Ok(entries) = fs::read_dir(profile_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("astr.stale-") && name.ends_with(".exe") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}
