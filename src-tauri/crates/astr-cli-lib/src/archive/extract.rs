use std::fs;
use std::io;
use std::path::Path;

use crate::error::{AppError, Result};
use crate::progress::{EventSink, ProgressEvent};

use super::ArchiveFormat;
use super::tar_gz::extract_tar_gz_flat;
use super::zip_ops::extract_zip_flat;

/// Extract a `.zip` or `.tar.gz` archive into `dest`, stripping a single common
/// top-level directory when present and preserving executable permissions.
pub fn extract_archive(
    archive_path: &Path,
    dest: &Path,
    format: ArchiveFormat,
    sink: Option<&dyn EventSink>,
) -> Result<()> {
    match format {
        ArchiveFormat::Zip => extract_zip_flat(archive_path, dest, sink)?,
        ArchiveFormat::TarGz => extract_tar_gz_flat(archive_path, dest, sink)?,
    }
    ensure_unix_executable_bits(dest)?;
    Ok(())
}

/// Ensure runtime binaries in `uv`/`uvx` and `bin/` are executable on Unix.
#[cfg(unix)]
pub fn ensure_unix_executable_bits(dest: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    fn make_executable(path: &Path) -> Result<()> {
        let metadata = fs::symlink_metadata(path)
            .map_err(|e| map_io_error("failed to read permissions for", path, e))?;
        // Do not follow symlinks (e.g. bin/python3 -> python3.12).
        if !metadata.is_file() {
            return Ok(());
        }
        let mut perms = metadata.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms)
            .map_err(|e| map_io_error("failed to set permissions for", path, e))?;
        Ok(())
    }

    for rel in ["uv", "uvx"] {
        let path = dest.join(rel);
        if fs::symlink_metadata(&path).is_ok() {
            make_executable(&path)?;
        }
    }

    let bin_dir = dest.join("bin");
    let entries = match fs::read_dir(&bin_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(map_io_error("failed to read bin directory", &bin_dir, e)),
    };

    for entry in entries {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        make_executable(&entry.path())?;
    }

    Ok(())
}

#[cfg(not(unix))]
pub fn ensure_unix_executable_bits(_dest: &Path) -> Result<()> {
    Ok(())
}

/// Map an I/O failure on an extraction target to an [`AppError`].
///
/// On Windows, sharing/lock violations (and access-denied when overwriting an
/// existing file, which commonly happens for running executables or loaded
/// DLLs) are reported as [`AppError::process_locking`] with the target path in
/// the error payload so callers can surface locked-file diagnostics without
/// coupling the extractor to process inspection.
pub(super) fn map_io_error(action: &str, path: &Path, error: io::Error) -> AppError {
    #[cfg(windows)]
    {
        let locked = match error.raw_os_error() {
            // ERROR_SHARING_VIOLATION (32) | ERROR_LOCK_VIOLATION (33)
            Some(32 | 33) => true,
            // ERROR_ACCESS_DENIED (5) when replacing an existing file.
            Some(5) => path.is_file(),
            _ => false,
        };
        if locked {
            return AppError::process_locking(format!(
                "{action} {path:?}: target file is locked by another process or not writable: {error}"
            ))
            .with_payload("path", path.display().to_string())
            .with_payload("reason", "locked");
        }
    }
    AppError::io(format!("{action} {path:?}: {error}"))
}

pub(super) fn archive_progress_id(archive_path: &Path) -> String {
    let Some(name) = archive_path.file_name().and_then(|name| name.to_str()) else {
        return "archive".to_string();
    };
    if let Some(stem) = name.strip_suffix(".tar.gz") {
        return stem.to_string();
    }
    archive_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name)
        .to_string()
}

pub(super) fn emit_extract_progress(
    sink: Option<&dyn EventSink>,
    archive_path: &Path,
    step: &str,
    message: String,
) {
    let Some(sink) = sink else {
        return;
    };
    sink.emit(ProgressEvent {
        kind: "deploy".to_string(),
        id: archive_progress_id(archive_path),
        step: step.to_string(),
        message,
        progress: None,
        downloaded: None,
        total: None,
    });
}

pub(super) fn write_entry<R>(
    out_path: &Path,
    is_dir: bool,
    reader: &mut R,
    unix_mode: Option<u32>,
    declared_size: Option<u64>,
) -> Result<()>
where
    R: io::Read,
{
    if is_dir {
        fs::create_dir_all(out_path)
            .map_err(|e| map_io_error("failed to create directory", out_path, e))?;
        return Ok(());
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| map_io_error("failed to create directory", parent, e))?;
    }

    let mut outfile = fs::File::create(out_path)
        .map_err(|error| map_io_error("failed to create file", out_path, error))?;
    let written = io::copy(reader, &mut outfile)
        .map_err(|error| map_io_error("failed to write file", out_path, error))?;
    if let Some(expected_size) = declared_size
        && written != expected_size
    {
        return Err(AppError::io(format!(
            "archive entry size mismatch: expected {expected_size} bytes, wrote {written} bytes",
        )));
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Some(mode) = unix_mode {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(out_path, fs::Permissions::from_mode(mode))
            .map_err(|e| map_io_error("failed to set permissions on", out_path, e))?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = unix_mode;
    Ok(())
}
