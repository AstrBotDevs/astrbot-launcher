//! Archive I/O: writing, reading, and extracting backup archives.

use std::fs::{self, File};
use std::io::Read as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use tar::Archive;

use super::filter::{append_data_dir_to_zip, parse_entry_rel_path, path_contains_pycache};
use super::types::BackupMetadata;
use crate::archive::{extract_tar_gz_mapped, extract_zip_mapped};
use crate::config::InstanceConfig;
use crate::error::{AppError, Result};
use crate::paths::Paths;

/// Check if a backup path is in tar.gz format.
pub(super) fn is_tar_gz(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".tar.gz"))
}

/// Common backup creation logic.
pub(super) fn create_backup_archive(
    paths: &Paths,
    instance: &InstanceConfig,
    instance_id: &str,
    auto_generated: bool,
) -> Result<String> {
    let backups_dir = paths.backups_dir();
    fs::create_dir_all(&backups_dir)
        .map_err(|e| AppError::backup(format!("Failed to create backups dir: {e}")))?;

    let core_dir = paths.instance_core_dir(instance_id);
    let data_dir = core_dir.join("data");

    let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let mut filename = if auto_generated {
        format!("{instance_id}-{timestamp}-auto.zip")
    } else {
        format!("{instance_id}-{timestamp}.zip")
    };
    let mut backup_path = backups_dir.join(&filename);
    // Avoid overwriting an existing backup created within the same second.
    if backup_path.exists() {
        let short = nanoid::nanoid!(8, &crate::config::INSTANCE_ID_ALPHABET);
        filename = if auto_generated {
            format!("{instance_id}-{timestamp}-{short}-auto.zip")
        } else {
            format!("{instance_id}-{timestamp}-{short}.zip")
        };
        backup_path = backups_dir.join(&filename);
    }

    let metadata = BackupMetadata {
        created_at: chrono::Utc::now().to_rfc3339(),
        instance_name: instance.name.clone(),
        instance_id: instance_id.to_string(),
        version: instance.version.clone(),
        auto_generated,
    };

    write_backup_archive(&backup_path, &metadata, &data_dir)?;

    Ok(backup_path
        .to_str()
        .ok_or_else(|| AppError::io("backup path is not valid UTF-8"))?
        .to_string())
}

fn write_backup_archive(
    archive_path: &Path,
    metadata: &BackupMetadata,
    data_dir: &Path,
) -> Result<()> {
    let file = File::create(archive_path)
        .map_err(|e| AppError::backup(format!("Failed to create backup archive: {e}")))?;
    let mut writer = zip::ZipWriter::new(file);

    let metadata_toml = toml::to_string_pretty(metadata)
        .map_err(|e| AppError::backup(format!("Failed to serialize metadata: {e}")))?;
    let options = zip::write::SimpleFileOptions::default();
    writer
        .start_file("backup.toml", options)
        .map_err(|e| AppError::backup(format!("Failed to add metadata: {e}")))?;
    writer
        .write_all(metadata_toml.as_bytes())
        .map_err(|e| AppError::backup(format!("Failed to write metadata: {e}")))?;

    if data_dir.exists() {
        append_data_dir_to_zip(&mut writer, data_dir, options)
            .map_err(|e| AppError::backup(format!("Failed to add data dir: {e}")))?;
    }

    writer
        .finish()
        .map_err(|e| AppError::backup(format!("Failed to finalize backup archive: {e}")))?;

    Ok(())
}

pub(super) fn read_backup_metadata(backup_path: &Path) -> Result<BackupMetadata> {
    if is_tar_gz(backup_path) {
        read_backup_metadata_tar_gz(backup_path)
    } else {
        read_backup_metadata_zip(backup_path)
    }
}

fn read_backup_metadata_tar_gz(backup_path: &Path) -> Result<BackupMetadata> {
    let file = File::open(backup_path)
        .map_err(|e| AppError::backup(format!("Failed to open backup: {e}")))?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    for entry in archive
        .entries()
        .map_err(|e| AppError::backup(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| AppError::backup(e.to_string()))?;
        let path = entry.path().map_err(|e| AppError::backup(e.to_string()))?;

        if path.to_str() == Some("backup.toml") {
            let mut content = String::new();
            entry
                .read_to_string(&mut content)
                .map_err(|e| AppError::backup(e.to_string()))?;
            return toml::from_str(&content)
                .map_err(|e| AppError::backup(format!("Failed to parse metadata: {e}")));
        }
    }

    Err(AppError::backup("backup.toml not found in tar.gz backup"))
}

fn read_backup_metadata_zip(backup_path: &Path) -> Result<BackupMetadata> {
    let file = File::open(backup_path)
        .map_err(|e| AppError::backup(format!("Failed to open backup: {e}")))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| AppError::backup(format!("Failed to read zip: {e}")))?;

    let mut entry = archive
        .by_name("backup.toml")
        .map_err(|e| AppError::backup(format!("backup.toml not found: {e}")))?;

    let mut content = String::new();
    entry
        .read_to_string(&mut content)
        .map_err(|e| AppError::backup(e.to_string()))?;

    toml::from_str(&content).map_err(|e| AppError::backup(format!("Failed to parse metadata: {e}")))
}

fn route_backup_entry(relative: &Path, core_dir: &Path) -> Option<PathBuf> {
    if relative == Path::new("backup.toml") {
        return None;
    }

    if relative.starts_with("data") {
        if path_contains_pycache(relative) {
            return None;
        }
        return Some(core_dir.join(relative));
    }
    if relative.starts_with("venv") {
        return None;
    }

    log::warn!(
        "Ignoring unsupported backup entry during restore: {}",
        relative.display()
    );
    None
}

/// Extract backup archive to instance directories.
pub(super) fn extract_backup_to_instance(
    backup_path: &Path,
    instance_dir: &Path,
    core_dir: &Path,
) -> Result<()> {
    let routing = |raw_path: &str| -> Option<PathBuf> {
        let relative = parse_entry_rel_path(raw_path)?;
        route_backup_entry(&relative, core_dir)
    };

    if is_tar_gz(backup_path) {
        extract_tar_gz_mapped(backup_path, instance_dir, routing, None)
    } else {
        extract_zip_mapped(backup_path, instance_dir, routing, None)
    }
    .map_err(|e| AppError::backup(format!("Failed to extract backup: {e}")))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn sample_metadata() -> BackupMetadata {
        BackupMetadata {
            created_at: "2026-01-01T00:00:00Z".to_string(),
            instance_name: "test-instance".to_string(),
            instance_id: "inst-test".to_string(),
            version: "v4.0.0".to_string(),
            auto_generated: false,
        }
    }

    #[test]
    fn filtered_archive_roundtrip_preserves_kept_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = temp.path().join("data");
        let files = [
            ("cmd_config.json", "cfg"),
            ("plugins/foo/dist/main.js", "plugin-dist"),
            ("dist/assets/index.js", "webui"),
            ("temp/upload.bin", "temp"),
            ("backups/old.zip", "old"),
        ];
        for (file, content) in &files {
            let path = data_dir.join(file);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdirs");
            fs::write(&path, content).expect("write fixture");
        }

        let archive_path = temp.path().join("roundtrip.zip");
        write_backup_archive(&archive_path, &sample_metadata(), &data_dir)
            .expect("archive should be written");

        let instance_dir = temp.path().join("restored-instance");
        let core_dir = instance_dir.join("core");
        extract_backup_to_instance(&archive_path, &instance_dir, &core_dir)
            .expect("restore should succeed");

        let restored = core_dir.join("data");
        assert_eq!(
            fs::read_to_string(restored.join("cmd_config.json")).expect("config restored"),
            "cfg"
        );
        assert_eq!(
            fs::read_to_string(restored.join("plugins/foo/dist/main.js"))
                .expect("plugin dist restored"),
            "plugin-dist"
        );
        assert!(!restored.join("dist").exists());
        assert!(!restored.join("temp").exists());
        assert!(!restored.join("backups").exists());
    }
}
