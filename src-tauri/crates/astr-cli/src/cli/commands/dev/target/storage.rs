//! Private files for external slots and immutable snapshots.
use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path};

use astr_cli_lib::error::{AppError, Result};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;

pub(super) fn digest(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part);
    }
    let mut key = String::with_capacity(64);
    for byte in digest.finalize() {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

// Every path below the trusted data root must be a real file/directory, never
// a project-controlled link. Also check intermediate components on first use.
fn checked_path(base: &Path, path: &Path) -> Result<()> {
    let invalid = || {
        AppError::config(
            "Expected a regular file under the managed data directory, without symlinks.",
        )
    };
    let mut current = base.to_owned();
    for component in path.strip_prefix(base).map_err(|_| invalid())?.components() {
        let Component::Normal(part) = component else {
            return Err(invalid());
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(m) => {
                if m.is_symlink()
                    || (if current == path {
                        !m.is_file()
                    } else {
                        !m.is_dir()
                    })
                {
                    return Err(invalid());
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt as _;
                    if m.file_attributes() & 0x400 != 0 {
                        return Err(invalid());
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) fn read(base: &Path, path: &Path) -> Result<Option<Vec<u8>>> {
    checked_path(base, path)?;
    match fs::read(path) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn stage(base: &Path, path: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    checked_path(base, path)?;
    let dir = path
        .parent()
        .ok_or_else(|| AppError::io("Invalid configuration directory"))?;
    fs::create_dir_all(dir)?;
    // Create with private permissions (0600 on Unix) alongside the destination.
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

pub(super) fn write_private(base: &Path, path: &Path, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    stage(base, path, &bytes)?
        .persist(path)
        .map_err(|e| AppError::from(e.error))?;
    if read(base, path)?.as_deref() != Some(&bytes) {
        return Err(AppError::io(
            "Could not verify the saved configuration. Review it before retrying.",
        ));
    }
    Ok(())
}

/// Content-addressed backups and schemas are never replaced in place.
pub(super) fn snapshot(base: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    if let Err(e) = stage(base, path, bytes)?.persist_noclobber(path)
        && e.error.kind() != ErrorKind::AlreadyExists
    {
        return Err(e.error.into());
    }
    if read(base, path)?.as_deref() != Some(bytes) {
        return Err(AppError::config(
            "Existing snapshot has different contents. Registration was not changed.",
        ));
    }
    Ok(())
}
