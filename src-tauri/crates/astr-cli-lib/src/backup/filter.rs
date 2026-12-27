//! Backup archive content filtering and safe entry path parsing.
//!
//! New archives exclude AstrBot runtime directories that are either
//! regenerable or CLI-owned:
//!
//! - `backups/`, `temp/`, `dist/` — matched **positionally** as direct
//!   children of the archive source root (`core/data`). Same-named
//!   directories deeper in the tree (e.g. `plugins/foo/dist`) are business
//!   data and are kept.
//! - `__pycache__/` — matched at any depth.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};

/// Direct children of `core/data` excluded from new backup archives.
const EXCLUDED_DATA_ROOT_DIRS: [&str; 3] = ["backups", "temp", "dist"];

pub(crate) fn path_contains_pycache(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == OsStr::new("__pycache__"))
}

/// Whether a path relative to the archive source root (`core/data`) is
/// excluded from new archives.
pub(crate) fn should_exclude_data_entry(relative: &Path) -> bool {
    if path_contains_pycache(relative) {
        return true;
    }
    match relative.components().next() {
        Some(first) => EXCLUDED_DATA_ROOT_DIRS
            .iter()
            .any(|excluded| first.as_os_str() == OsStr::new(excluded)),
        None => false,
    }
}

/// Convert an archive entry path to a relative PathBuf, rejecting empty,
/// traversal, Windows drive-prefixed, or control-character-containing paths.
pub(crate) fn parse_entry_rel_path(raw: &str) -> Option<PathBuf> {
    if raw.chars().any(|c| c.is_control()) {
        return None;
    }

    let normalized = raw.replace('\\', "/");
    let first = normalized.split('/').next()?;
    let bytes = normalized.as_bytes();
    let has_windows_drive_prefix =
        bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic();
    if first.is_empty() || has_windows_drive_prefix {
        return None;
    }

    let mut relative = PathBuf::new();

    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            _ => relative.push(part),
        }
    }

    if relative.as_os_str().is_empty() {
        return None;
    }

    Some(relative)
}

/// Append the instance data directory to the archive, skipping excluded
/// directories (and their subtrees) and `__pycache__` at any depth.
pub(crate) fn append_data_dir_to_zip<W: io::Write + io::Seek>(
    writer: &mut zip::ZipWriter<W>,
    data_dir: &Path,
    options: zip::write::SimpleFileOptions,
) -> Result<()> {
    let mut iter = walkdir::WalkDir::new(data_dir).into_iter();
    while let Some(entry) = iter.next() {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        let path = entry.path();

        let relative = path
            .strip_prefix(data_dir)
            .map_err(|e| AppError::io(e.to_string()))?;

        if entry.file_type().is_dir() && should_exclude_data_entry(relative) {
            iter.skip_current_dir();
            continue;
        }
        if entry.file_type().is_file() && should_exclude_data_entry(relative) {
            continue;
        }

        // Use forward slashes in archive paths per ZIP spec, regardless of OS.
        let rel_parts: Vec<_> = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        let archive_path = format!("data/{}", rel_parts.join("/"));

        if entry.file_type().is_dir() {
            if path != data_dir {
                writer
                    .add_directory(&archive_path, options)
                    .map_err(|e| AppError::io(e.to_string()))?;
            }
            continue;
        }

        if entry.file_type().is_file() {
            writer
                .start_file(&archive_path, options)
                .map_err(|e| AppError::io(e.to_string()))?;
            let mut f = std::fs::File::open(path).map_err(|e| AppError::io(e.to_string()))?;
            io::copy(&mut f, writer).map_err(|e| AppError::io(e.to_string()))?;
        }
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn excludes_only_direct_children_of_the_data_root() {
        let cases: Vec<(PathBuf, bool)> = vec![
            (PathBuf::from("backups"), true),
            (PathBuf::from("backups/old.zip"), true),
            (PathBuf::from("temp"), true),
            (PathBuf::from("temp/upload.bin"), true),
            (PathBuf::from("dist"), true),
            (PathBuf::from("dist/assets/index.js"), true),
            (PathBuf::from("plugins/foo/dist"), false),
            (PathBuf::from("plugins/foo/dist/main.js"), false),
            (PathBuf::from("plugins/backups/data.json"), false),
            (PathBuf::from("plugins/demo/temp/cache.bin"), false),
            (PathBuf::from("__pycache__"), true),
            (PathBuf::from("__pycache__/mod.pyc"), true),
            (PathBuf::from("plugins/demo/__pycache__"), true),
            (PathBuf::from("plugins/demo/__pycache__/mod.pyc"), true),
            (PathBuf::from("a/b/c/d/__pycache__/mod.pyc"), true),
            (PathBuf::from("cmd_config.json"), false),
            (PathBuf::from("plugins/demo/main.py"), false),
            (PathBuf::from("data_v2/distill.bin"), false),
        ];
        for (relative, expected) in cases {
            assert_eq!(
                should_exclude_data_entry(&relative),
                expected,
                "unexpected filter decision for {}",
                relative.display()
            );
        }
    }

    #[test]
    fn parse_entry_rel_path_rejects_traversal_and_absolute() {
        assert_eq!(
            parse_entry_rel_path("data/plugins/a.py"),
            Some(PathBuf::from("data/plugins/a.py"))
        );
        assert_eq!(
            parse_entry_rel_path("data\\plugins\\a.py"),
            Some(PathBuf::from("data/plugins/a.py"))
        );
        assert!(parse_entry_rel_path("../escape").is_none());
        assert!(parse_entry_rel_path("data/../../escape").is_none());
        assert!(parse_entry_rel_path("/etc/passwd").is_none());
        assert!(parse_entry_rel_path("C:/Windows/evil").is_none());
        assert!(parse_entry_rel_path("").is_none());
    }

    fn archive_names_for_fixture() -> Vec<String> {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = temp.path().join("data");
        let files = [
            "cmd_config.json",
            "backups/auto.zip",
            "temp/upload.bin",
            "dist/assets/index.js",
            "plugins/foo/dist/main.js",
            "plugins/foo/__pycache__/main.pyc",
            "plugins/backups/keep.json",
        ];
        for file in &files {
            let path = data_dir.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdirs");
            std::fs::write(&path, b"x").expect("write fixture");
        }

        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        append_data_dir_to_zip(
            &mut writer,
            &data_dir,
            zip::write::SimpleFileOptions::default(),
        )
        .expect("append data dir");
        let cursor = writer.finish().expect("finish archive");

        let mut archive = zip::ZipArchive::new(cursor).expect("reopen archive");
        let mut names: Vec<String> = (0..archive.len())
            .map(|i| {
                archive
                    .by_index(i)
                    .expect("entry")
                    .name()
                    .expect("valid utf8 name")
                    .to_string()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn traversal_skips_excluded_subtrees_and_keeps_business_data() {
        let names = archive_names_for_fixture();
        let has = |name: &str| names.iter().any(|n| n == name);

        assert!(has("data/cmd_config.json"));
        assert!(has("data/plugins/foo/dist/main.js"));
        assert!(has("data/plugins/backups/keep.json"));
        assert!(!has("data/backups/auto.zip"), "direct backups/ excluded");
        assert!(!has("data/temp/upload.bin"), "direct temp/ excluded");
        assert!(!has("data/dist/assets/index.js"), "direct dist/ excluded");
        assert!(
            !names.iter().any(|n| n.contains("__pycache__")),
            "__pycache__ excluded at any depth: {names:?}"
        );
        assert!(!has("data/backups/"));
        assert!(!has("data/temp/"));
        assert!(!has("data/dist/"));
    }

    #[test]
    fn empty_after_filter_still_produces_valid_archive() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = temp.path().join("data");
        std::fs::create_dir_all(data_dir.join("dist/assets")).expect("mkdirs");
        std::fs::write(data_dir.join("dist/assets/index.js"), b"x").expect("write");

        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file("backup.toml", zip::write::SimpleFileOptions::default())
            .expect("start backup.toml");
        writer.write_all(b"k = 1").expect("write backup.toml");
        append_data_dir_to_zip(
            &mut writer,
            &data_dir,
            zip::write::SimpleFileOptions::default(),
        )
        .expect("append data dir");
        let cursor = writer.finish().expect("finish archive");

        let archive = zip::ZipArchive::new(cursor).expect("reopen archive");
        assert_eq!(archive.len(), 1, "only backup.toml should remain");
    }
}
