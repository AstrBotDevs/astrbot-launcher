//! Backup repository: listing, deletion, and pending-restore detection.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use super::archive::read_backup_metadata;
use super::types::{BackupInfo, BackupMetadata};
use crate::config::validate_instance_id;
use crate::error::{AppError, Result};
use crate::paths::Paths;

pub fn list_backups(paths: &Paths) -> Result<Vec<BackupInfo>> {
    list_backups_in(&paths.backups_dir())
}

/// List all backups, parsing each archive's metadata directly.
pub(crate) fn list_backups_in(backups_dir: &Path) -> Result<Vec<BackupInfo>> {
    if !backups_dir.exists() {
        return Ok(Vec::new());
    }
    let mut backups = Vec::new();

    for entry in fs::read_dir(backups_dir)
        .map_err(|e| AppError::backup(format!("Failed to read backups dir: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::backup(e.to_string()))?;
        let path = entry.path();

        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            log::warn!("Skipping backup with non-UTF-8 filename: {:?}", path);
            continue;
        };
        if !(fname.ends_with(".tar.gz") || fname.ends_with(".zip")) {
            continue;
        }
        let Some(path_str) = path.to_str() else {
            log::warn!("Skipping backup with non-UTF-8 path: {:?}", path);
            continue;
        };

        backups.push(row_for_archive(fname, path_str, &path));
    }

    backups.sort_by(|a, b| b.metadata.created_at.cmp(&a.metadata.created_at));

    Ok(backups)
}

fn row_for_archive(fname: &str, path_str: &str, path: &Path) -> BackupInfo {
    match read_backup_metadata(path) {
        Ok(metadata) => BackupInfo {
            filename: fname.to_string(),
            path: path_str.to_string(),
            metadata,
            corrupted: false,
            parse_error: None,
        },
        Err(e) => BackupInfo {
            filename: fname.to_string(),
            path: path_str.to_string(),
            metadata: placeholder_metadata("(corrupted backup)"),
            corrupted: true,
            parse_error: Some(e.to_string()),
        },
    }
}

fn placeholder_metadata(instance_name: &str) -> BackupMetadata {
    BackupMetadata {
        created_at: String::new(),
        instance_name: instance_name.to_string(),
        instance_id: String::new(),
        version: String::new(),
        auto_generated: false,
    }
}

pub fn delete_backup(paths: &Paths, backup_path: &str) -> Result<()> {
    log::info!("Deleting backup {:?}", backup_path);
    let path = crate::config::resolve_backup_path(paths, backup_path, false)?;
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|e| AppError::backup(format!("Failed to delete backup: {e}")))?;
    }
    Ok(())
}

/// Find the latest auto-generated backup for the specified instance, if any.
///
/// Used by the re-upgrade guard to detect unfinished upgrade/downgrade
/// recovery flows.
pub fn find_pending_auto_backup(paths: &Paths, instance_id: &str) -> Result<Option<BackupInfo>> {
    validate_instance_id(instance_id)?;
    Ok(pending_auto_backups_by_instance_in(&paths.backups_dir()).remove(instance_id))
}

pub(crate) fn pending_auto_backups_by_instance_in(
    backups_dir: &Path,
) -> BTreeMap<String, BackupInfo> {
    let mut latest: BTreeMap<String, (BackupInfo, SystemTime)> = BTreeMap::new();
    let Ok(entries) = fs::read_dir(backups_dir) else {
        return BTreeMap::new();
    };

    for entry in entries.flatten() {
        let path = entry.path();

        let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
            log::warn!("Skipping backup with non-UTF-8 filename: {:?}", path);
            continue;
        };
        let is_supported = filename.ends_with(".zip") || filename.ends_with(".tar.gz");
        // Auto-generated archives are named `<instance_id>-<timestamp>-auto.*`,
        // but the authoritative instance id lives inside the metadata — use
        // the filename only as a cheap pre-filter.
        if !is_supported || !filename.contains("-auto") {
            continue;
        }

        let Ok(stat) = fs::metadata(&path) else {
            continue;
        };
        let Ok(mtime) = stat.modified() else {
            continue;
        };

        let metadata = match read_backup_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) => {
                log::warn!("Backup metadata unavailable for {:?}: {}", path, e);
                continue;
            }
        };
        if !metadata.auto_generated {
            continue;
        }

        let Some(path_str) = path.to_str() else {
            log::warn!("Skipping backup with non-UTF-8 path: {:?}", path);
            continue;
        };
        let info = BackupInfo {
            filename: filename.to_string(),
            path: path_str.to_string(),
            metadata,
            corrupted: false,
            parse_error: None,
        };
        let instance_id = info.metadata.instance_id.clone();

        match latest.get(&instance_id) {
            None => {
                latest.insert(instance_id, (info, mtime));
            }
            Some((current, current_mtime)) => {
                let is_newer = mtime
                    .cmp(current_mtime)
                    .then_with(|| info.metadata.created_at.cmp(&current.metadata.created_at))
                    .is_gt();
                if is_newer {
                    latest.insert(instance_id, (info, mtime));
                }
            }
        }
    }

    latest
        .into_iter()
        .map(|(instance_id, (backup, _))| (instance_id, backup))
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::io::Write as _;
    use std::path::PathBuf;

    use super::*;
    use crate::backup::types::BackupMetadata;

    fn sample_metadata(instance_id: &str) -> BackupMetadata {
        BackupMetadata {
            created_at: "2026-01-01T00:00:00Z".to_string(),
            instance_name: "test-instance".to_string(),
            instance_id: instance_id.to_string(),
            version: "v4.0.0".to_string(),
            auto_generated: false,
        }
    }

    fn write_fixture_zip_with(
        dir: &Path,
        filename: &str,
        payload_bytes: usize,
        metadata: &BackupMetadata,
    ) -> String {
        let path = dir.join(filename);
        let file = fs::File::create(&path).expect("create fixture");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        writer
            .start_file("backup.toml", options)
            .expect("start toml");
        let toml = toml::to_string_pretty(metadata).expect("serialize");
        writer.write_all(toml.as_bytes()).expect("write toml");
        writer
            .start_file("data/blob.bin", options)
            .expect("start blob");
        writer
            .write_all(&vec![7u8; payload_bytes])
            .expect("write blob");
        writer.finish().expect("finish fixture");
        filename.to_string()
    }

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().expect("tempdir");
        let backups_dir = temp.path().join("backups");
        fs::create_dir_all(&backups_dir).expect("create backups dir");
        (temp, backups_dir)
    }

    #[test]
    fn list_reads_metadata_directly_and_sorts_newest_first() {
        let (_temp, backups_dir) = setup();
        write_fixture_zip_with(
            &backups_dir,
            "older.zip",
            64,
            &BackupMetadata {
                created_at: "2026-01-01T00:00:00Z".to_string(),
                ..sample_metadata("inst-1")
            },
        );
        write_fixture_zip_with(
            &backups_dir,
            "newer.zip",
            64,
            &BackupMetadata {
                created_at: "2026-02-01T00:00:00Z".to_string(),
                ..sample_metadata("inst-1")
            },
        );
        fs::write(backups_dir.join("notes.txt"), b"not a backup").expect("write distractor");

        let rows = list_backups_in(&backups_dir).expect("list");

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].filename, "newer.zip");
        assert_eq!(rows[1].filename, "older.zip");
        assert!(rows.iter().all(|r| !r.corrupted));
        assert_eq!(rows[0].metadata.instance_id, "inst-1");
    }

    #[test]
    fn corrupted_archive_surfaces_as_corrupted_row() {
        let (_temp, backups_dir) = setup();
        fs::write(backups_dir.join("broken.zip"), b"not a zip at all").expect("write garbage");

        let rows = list_backups_in(&backups_dir).expect("list");

        assert_eq!(rows.len(), 1);
        assert!(rows[0].corrupted);
        assert!(rows[0].parse_error.is_some());
    }

    fn auto_metadata(instance_id: &str, created_at: &str) -> BackupMetadata {
        BackupMetadata {
            created_at: created_at.to_string(),
            auto_generated: true,
            ..sample_metadata(instance_id)
        }
    }

    #[test]
    fn pending_auto_backup_is_found_by_direct_scan() {
        let (_temp, backups_dir) = setup();

        write_fixture_zip_with(
            &backups_dir,
            "inst-1-20260101_000000-auto.zip",
            64,
            &auto_metadata("inst-1", "2026-01-01T00:00:00Z"),
        );
        write_fixture_zip_with(
            &backups_dir,
            "inst-1-20260102_000000.zip",
            64,
            &sample_metadata("inst-1"),
        );
        write_fixture_zip_with(
            &backups_dir,
            "inst-2-20260103_000000-auto.zip",
            64,
            &auto_metadata("inst-2", "2026-01-03T00:00:00Z"),
        );

        let found = pending_auto_backups_by_instance_in(&backups_dir)
            .remove("inst-1")
            .expect("auto backup must be found");
        assert_eq!(found.metadata.instance_id, "inst-1");
        assert!(found.metadata.auto_generated);

        assert!(!pending_auto_backups_by_instance_in(&backups_dir).contains_key("inst-3"));
    }

    #[test]
    fn pending_auto_backup_tolerates_corrupted_candidate() {
        let (_temp, backups_dir) = setup();
        fs::write(
            backups_dir.join("inst-1-20260101_000000-auto.zip"),
            b"garbage",
        )
        .expect("write garbage");

        let index = pending_auto_backups_by_instance_in(&backups_dir);
        assert!(
            !index.contains_key("inst-1"),
            "a corrupted candidate must not crash the scan or produce an entry"
        );
    }

    #[test]
    fn pending_auto_backup_index_picks_newest_per_instance() {
        let (_temp, backups_dir) = setup();
        write_fixture_zip_with(
            &backups_dir,
            "inst-1-20260101_000000-auto.zip",
            8,
            &auto_metadata("inst-1", "2026-01-01T00:00:00Z"),
        );
        write_fixture_zip_with(
            &backups_dir,
            "inst-1-20260102_000000-auto.zip",
            8,
            &auto_metadata("inst-1", "2026-01-02T00:00:00Z"),
        );
        write_fixture_zip_with(
            &backups_dir,
            "inst-2-20260101_000000-auto.zip",
            8,
            &auto_metadata("inst-2", "2026-01-01T00:00:00Z"),
        );

        let index = pending_auto_backups_by_instance_in(&backups_dir);
        assert_eq!(index.len(), 2);
        assert_eq!(index["inst-1"].filename, "inst-1-20260102_000000-auto.zip");
        assert_eq!(index["inst-2"].filename, "inst-2-20260101_000000-auto.zip");
    }
}
