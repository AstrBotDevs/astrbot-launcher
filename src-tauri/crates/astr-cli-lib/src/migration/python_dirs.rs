//! Migrate legacy `python/` and `compat_python/` directories into the unified
//! `components/python/{py312,py310}` layout and repair `pyvenv.cfg` paths.

use std::fs;
use std::path::{Path, PathBuf};

fn move_dir(src: &Path, dst: &Path, warnings: &mut Vec<String>) {
    if !src.is_dir() {
        return;
    }
    if dst.exists() {
        if let Err(err) = fs::remove_dir_all(src) {
            warnings.push(format!(
                "Failed to remove duplicate legacy runtime {}: {err}",
                src.display()
            ));
        }
        return;
    }
    if let Some(parent) = dst.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        warnings.push(format!("Failed to create {}: {err}", parent.display()));
        return;
    }
    if let Err(err) = fs::rename(src, dst) {
        warnings.push(format!(
            "Failed to move {} to {}: {err}",
            src.display(),
            dst.display()
        ));
    }
}

fn normalized_path(path: &Path) -> Option<String> {
    let raw = match path.canonicalize() {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(_) => path.to_string_lossy().into_owned(),
    };
    // Strip the Windows verbatim prefix (`\\?\`) so replacements match the
    // plain paths recorded in `pyvenv.cfg`.
    Some(raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string())
}

fn fix_pyvenv_cfgs(root: &Path, replacements: &[(String, String)], warnings: &mut Vec<String>) {
    let instances_dir = root.join("instances");
    let Ok(entries) = fs::read_dir(&instances_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let pyvenv = entry.path().join("venv").join("pyvenv.cfg");
        if !pyvenv.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&pyvenv) else {
            continue;
        };
        let mut updated = content.clone();
        for (legacy, target) in replacements {
            updated = updated.replace(legacy, target);
            #[cfg(windows)]
            {
                updated = updated.replace(&legacy.replace('\\', "/"), &target.replace('\\', "/"));
                updated = updated.replace(&legacy.replace('/', "\\"), &target.replace('/', "\\"));
            }
        }
        if updated != content
            && let Err(err) = fs::write(&pyvenv, updated)
        {
            warnings.push(format!("Failed to update {}: {err}", pyvenv.display()));
        }
    }
}

pub fn migrate_legacy_python_dirs(root: &Path, warnings: &mut Vec<String>) {
    let pairs: [(PathBuf, PathBuf); 2] = [
        (
            root.join("python"),
            root.join("components").join("python").join("py312"),
        ),
        (
            root.join("compat_python"),
            root.join("components").join("python").join("py310"),
        ),
    ];

    let mut replacements = Vec::new();
    for (src, dst) in &pairs {
        if let (Some(old), Some(new)) = (normalized_path(src), normalized_path(dst))
            && old != new
        {
            replacements.push((old, new));
        }
        move_dir(src, dst, warnings);
    }

    if !replacements.is_empty() {
        fix_pyvenv_cfgs(root, &replacements, warnings);
    }
}
