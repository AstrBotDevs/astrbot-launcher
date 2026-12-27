//! Reusable filesystem helpers for staged installs, atomic directory swaps,
//! and recursive copies.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};

/// Removes an uncommitted staging directory on drop.
pub struct StagingDirGuard {
    path: PathBuf,
    committed: bool,
}

impl StagingDirGuard {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            committed: false,
        }
    }

    /// Mark the staging directory as committed so it is not deleted on drop.
    pub fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = remove_dir_all_if_exists(&self.path);
        }
    }
}

/// Remove a directory tree if it exists, ignoring `NotFound`.
pub fn remove_dir_all_if_exists(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::io(format!(
            "Failed to remove directory {:?}: {}",
            path, e
        ))),
    }
}

/// Atomically swap `staging_dir` into `target_dir`, keeping a temporary backup
/// of any existing target so a failed rename rolls back cleanly.
pub fn replace_dir(staging_dir: &Path, target_dir: &Path) -> Result<()> {
    if !target_dir.exists() {
        return fs::rename(staging_dir, target_dir).map_err(|e| {
            AppError::io(format!(
                "Failed to move {} to {}: {}",
                staging_dir.display(),
                target_dir.display(),
                e
            ))
        });
    }

    let parent = target_dir
        .parent()
        .ok_or_else(|| AppError::io(format!("Target dir has no parent: {:?}", target_dir)))?;
    let dir_label = target_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dir".to_string());
    let backup_dir = parent.join(format!(".{}.backup-{}", dir_label, uuid::Uuid::new_v4()));

    fs::rename(target_dir, &backup_dir).map_err(|e| {
        AppError::io(format!(
            "Failed to move existing {} to backup {}: {}",
            target_dir.display(),
            backup_dir.display(),
            e
        ))
    })?;

    if let Err(rename_err) = fs::rename(staging_dir, target_dir) {
        let _ = remove_dir_all_if_exists(target_dir);
        if let Err(rollback_err) = fs::rename(&backup_dir, target_dir) {
            return Err(AppError::io(format!(
                "Failed to install {}: {}; rollback from {} also failed: {}",
                target_dir.display(),
                rename_err,
                backup_dir.display(),
                rollback_err
            )));
        }
        return Err(AppError::io(format!(
            "Failed to install {}: {}",
            target_dir.display(),
            rename_err
        )));
    }

    if let Err(e) = fs::remove_dir_all(&backup_dir) {
        log::warn!("Failed to remove old backup {:?}: {}", backup_dir, e);
    }

    Ok(())
}

/// Recursively copy a file or directory from `source` to `target`.
pub fn copy_path(source: &Path, target: &Path) -> Result<()> {
    let metadata = fs::metadata(source)
        .map_err(|e| AppError::io(format!("Failed to read metadata {:?}: {}", source, e)))?;

    if metadata.is_dir() {
        copy_dir_recursive(source, target)
    } else {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                AppError::io(format!("Failed to create directory {:?}: {}", parent, e))
            })?;
        }
        fs::copy(source, target).map_err(|e| {
            AppError::io(format!(
                "Failed to copy {:?} to {:?}: {}",
                source, target, e
            ))
        })?;
        Ok(())
    }
}

fn copy_dir_recursive(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)
        .map_err(|e| AppError::io(format!("Failed to create directory {:?}: {}", target, e)))?;

    for entry in fs::read_dir(source)
        .map_err(|e| AppError::io(format!("Failed to read directory {:?}: {}", source, e)))?
    {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        let file_type = entry.file_type().map_err(|e| AppError::io(e.to_string()))?;

        if file_type.is_dir() {
            copy_dir_recursive(&source_path, &target_path)?;
        } else if file_type.is_file() {
            copy_path(&source_path, &target_path)?;
        }
    }

    Ok(())
}
