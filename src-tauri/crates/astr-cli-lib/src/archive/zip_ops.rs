use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
use crate::progress::EventSink;

use super::extract::{emit_extract_progress, map_io_error, write_entry};
use super::links::{QueuedSymlink, create_queued_symlinks, queue_symlink};
use super::path::{
    detect_common_top_dir, parse_entry_rel_path, resolve_within_dir, strip_common_top_dir,
};

/// Extract zip entries using a caller-provided destination resolver.
///
/// Returning `None` from `destination_for` skips the entry.
pub fn extract_zip_mapped<F>(
    archive_path: &Path,
    dest_dir: &Path,
    mut destination_for: F,
    sink: Option<&dyn EventSink>,
) -> Result<()>
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    fs::create_dir_all(dest_dir)
        .map_err(|e| map_io_error("failed to create directory", dest_dir, e))?;
    let file = fs::File::open(archive_path)
        .map_err(|e| map_io_error("failed to open archive", archive_path, e))?;
    let mut archive = zip::ZipArchive::new(file)?;
    let total_entries = archive.len();
    let mut pending_symlinks: Vec<QueuedSymlink> = Vec::new();

    emit_extract_progress(
        sink,
        archive_path,
        "extract",
        "Extracting archive...".to_string(),
    );

    for index in 0..total_entries {
        let mut entry = archive.by_index(index)?;

        let raw_name = entry.name()?.into_owned();

        if parse_entry_rel_path(&raw_name).is_none() {
            return Err(AppError::io(format!(
                "archive contains unsafe zip path: {raw_name:?}"
            )));
        }

        if let Some(out_path) = destination_for(&raw_name) {
            let resolved_out_path = resolve_within_dir(dest_dir, &out_path)?;

            if entry.is_symlink() {
                let mut target = String::new();
                entry.read_to_string(&mut target)?;
                let pending = queue_symlink(&resolved_out_path, Path::new(&target), dest_dir)?;
                pending_symlinks.push(pending);
            } else {
                let is_dir = entry.is_dir();
                let unix_mode = entry.unix_mode();
                let declared_size = if is_dir { None } else { Some(entry.size()) };
                write_entry(
                    &resolved_out_path,
                    is_dir,
                    &mut entry,
                    unix_mode,
                    declared_size,
                )?;
            }
        }
    }

    create_queued_symlinks(pending_symlinks)?;

    emit_extract_progress(
        sink,
        archive_path,
        "done",
        "Extraction complete".to_string(),
    );

    Ok(())
}

/// Extract zip archive to dest_dir, stripping the top-level directory from the archive.
pub fn extract_zip_flat(
    archive_path: &Path,
    dest_dir: &Path,
    sink: Option<&dyn EventSink>,
) -> Result<()> {
    let top_dir = {
        let file = fs::File::open(archive_path)
            .map_err(|e| map_io_error("failed to open archive", archive_path, e))?;
        let archive = zip::ZipArchive::new(file)?;
        let file_names = archive
            .file_names()
            .map(|name| name.map(|name| name.into_owned()).map_err(AppError::from))
            .collect::<Result<Vec<_>>>()?;
        detect_common_top_dir(file_names.iter().map(String::as_str))
    };

    extract_zip_mapped(
        archive_path,
        dest_dir,
        |raw_path| {
            let relative = parse_entry_rel_path(raw_path)?;
            let stripped = strip_common_top_dir(&relative, top_dir.as_deref())?;
            Some(dest_dir.join(stripped))
        },
        sink,
    )
}
