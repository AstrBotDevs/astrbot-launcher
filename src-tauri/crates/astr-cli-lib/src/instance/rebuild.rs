//! Rebuild instance and version manifest entries by scanning the data directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::config::{
    AppManifest, DEFAULT_INSTANCE_HOST, InstalledVersion, InstanceConfig, validate_instance_id,
};
use crate::error::{AppError, Result};
use crate::instance::crud::{builtin_instance_config, is_reserved_instance_id};
use crate::paths::{DEFAULT_INSTANCE_ID, Paths};

#[derive(Debug, Clone, Serialize)]
pub struct RebuildInstanceManifestResult {
    pub instances: usize,
    pub versions: usize,
}

/// Content fingerprint of the manifest fields the rebuild REPLACES
/// (`instances`, `installed_versions`).
fn manifest_fingerprint(manifest: &AppManifest) -> Result<String> {
    let sorted_instances: BTreeMap<&String, &InstanceConfig> = manifest.instances.iter().collect();
    let payload = serde_json::to_vec(&(&sorted_instances, &manifest.installed_versions))
        .map_err(|e| AppError::config(e.to_string()))?;
    Ok(blake3::hash(&payload).to_hex().to_string())
}

/// Refuse the rebuild commit when the manifest changed after the scan began:
/// overwriting would silently clobber the concurrent change.
fn ensure_manifest_unchanged(before: &str, manifest: &AppManifest) -> Result<()> {
    if manifest_fingerprint(manifest)? == before {
        Ok(())
    } else {
        Err(AppError::other(
            "Manifest changed while rebuild scan was running (concurrent instance/version operation). Rebuild aborted to avoid overwriting it; please retry.",
        ))
    }
}

pub fn rebuild_instance_manifest_from_disk(paths: &Paths) -> Result<RebuildInstanceManifestResult> {
    let before = AppManifest::load(paths)?;
    let fingerprint_before = manifest_fingerprint(&before)?;

    let installed_versions = scan_installed_versions(paths)?;
    let instances = scan_instances(paths, &before.instances)?;
    let instance_count = instances.len();
    let version_count = installed_versions.len();

    AppManifest::update(paths, move |manifest| {
        ensure_manifest_unchanged(&fingerprint_before, manifest)?;
        manifest.installed_versions = installed_versions;
        manifest.instances = instances;
        Ok(())
    })?;

    Ok(RebuildInstanceManifestResult {
        instances: instance_count,
        versions: version_count,
    })
}

fn scan_installed_versions(paths: &Paths) -> Result<Vec<InstalledVersion>> {
    let versions_dir = paths.versions_dir();
    if !versions_dir.exists() {
        return Ok(Vec::new());
    }

    let mut versions = Vec::new();
    for entry in fs::read_dir(&versions_dir)
        .map_err(|e| AppError::io(format!("Failed to read versions dir: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
            log::warn!(
                "Skipping version archive with non-UTF-8 filename: {:?}",
                path
            );
            continue;
        };
        let Some(version) = filename.strip_suffix(".zip") else {
            continue;
        };
        let Some(zip_path) = path.to_str() else {
            log::warn!("Skipping version archive with non-UTF-8 path: {:?}", path);
            continue;
        };

        versions.push(InstalledVersion {
            version: version.to_string(),
            zip_path: zip_path.to_string(),
            sha256: crate::download::sha256_file(&path).ok(),
        });
    }

    Ok(versions)
}

fn scan_instances(
    paths: &Paths,
    existing: &BTreeMap<String, InstanceConfig>,
) -> Result<BTreeMap<String, InstanceConfig>> {
    let instances_dir = paths.instances_dir();
    if !instances_dir.exists() {
        return Ok(BTreeMap::new());
    }

    let mut instances = BTreeMap::new();

    for entry in fs::read_dir(&instances_dir)
        .map_err(|e| AppError::io(format!("Failed to read instances dir: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::io(e.to_string()))?;
        if !entry
            .file_type()
            .map_err(|e| AppError::io(e.to_string()))?
            .is_dir()
        {
            continue;
        }

        let Some(instance_id) = entry.file_name().to_str().map(str::to_string) else {
            log::warn!(
                "Skipping instance directory with non-UTF-8 name: {:?}",
                entry.path()
            );
            continue;
        };
        if let Err(error) = validate_instance_id(&instance_id) {
            log::warn!(
                "Skipping invalid instance directory {}: {}",
                instance_id,
                error
            );
            continue;
        }

        // Windows treats `Default`/`default.`/`default ` as the same directory;
        // normalize every reserved-equivalent name to the canonical built-in
        // key so a stray-cased directory can never fork a second default row.
        let canonical_id: &str = if is_reserved_instance_id(&instance_id) {
            DEFAULT_INSTANCE_ID
        } else {
            &instance_id
        };

        let instance_dir = entry.path();
        let discovered_version = if looks_like_instance_dir(&instance_dir) {
            read_pyproject_version(&instance_dir)
        } else {
            None
        };
        let Some(version) = discovered_version else {
            // A freshly created instance has an empty directory until its first
            // deploy; likewise a temporarily unreadable `pyproject.toml` must
            // not silently erase an already registered instance from the
            // manifest. The built-in instance is special: even a bare
            // unrecognized directory (or no directory at all) keeps/adopts
            // the always-present built-in row.
            if let Some(prev) = existing.get(canonical_id) {
                log::warn!(
                    "Instance '{}' has no recognizable Core metadata yet; keeping its registered manifest entry (version {})",
                    canonical_id,
                    prev.version
                );
                instances.insert(canonical_id.to_string(), prev.clone());
            } else if canonical_id == DEFAULT_INSTANCE_ID {
                log::warn!(
                    "Adopting unrecognized directory {:?} as the built-in instance",
                    instance_dir
                );
                instances.insert(canonical_id.to_string(), builtin_instance_config());
            } else {
                log::warn!(
                    "Skipping unrecognized instance directory not present in manifest: {:?}",
                    instance_dir
                );
            }
            continue;
        };

        let name = if canonical_id == DEFAULT_INSTANCE_ID {
            // Keep the built-in row's display name across rebuilds.
            existing
                .get(canonical_id)
                .map(|prev| prev.name.clone())
                .unwrap_or_else(|| builtin_instance_config().name)
        } else {
            default_instance_name(canonical_id)
        };
        let instance = InstanceConfig {
            name,
            version,
            host: DEFAULT_INSTANCE_HOST.to_string(),
            port: 0,
            check_update_enabled: true,
        };

        instances.insert(canonical_id.to_string(), instance);
    }

    // The built-in instance always exists, even when neither the previous
    // manifest nor the disk knew about it.
    instances
        .entry(DEFAULT_INSTANCE_ID.to_string())
        .or_insert_with(builtin_instance_config);

    Ok(instances)
}

fn looks_like_instance_dir(instance_dir: &Path) -> bool {
    let core_dir = instance_dir.join("core");
    instance_dir.join("venv").exists()
        || core_dir.join("main.py").exists()
        || core_dir.join("data").exists()
        || core_dir.join("pyproject.toml").exists()
        || core_dir.join("requirements.txt").exists()
}

fn read_pyproject_version(instance_dir: &Path) -> Option<String> {
    let pyproject_path = instance_dir.join("core").join("pyproject.toml");
    let content = fs::read_to_string(&pyproject_path).ok()?;
    let value = match toml::from_str::<toml::Value>(&content) {
        Ok(value) => value,
        Err(error) => {
            log::warn!("Failed to parse {:?}: {}", pyproject_path, error);
            return None;
        }
    };
    let version = value
        .get("project")
        .and_then(|project| project.get("version"))
        .and_then(toml::Value::as_str)?
        .trim();

    if version.is_empty() {
        return None;
    }
    if version.starts_with('v') {
        Some(version.to_string())
    } else {
        Some(format!("v{version}"))
    }
}

fn default_instance_name(instance_id: &str) -> String {
    let short_id: String = instance_id.chars().take(8).collect();
    format!("Rev {short_id}")
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn instance(name: &str) -> InstanceConfig {
        InstanceConfig {
            name: name.to_string(),
            version: "v4.0.0".to_string(),
            host: DEFAULT_INSTANCE_HOST.to_string(),
            port: 0,
            check_update_enabled: true,
        }
    }

    #[test]
    fn fingerprint_is_stable_across_insertion_order() {
        let mut a = AppManifest::default();
        a.instances.insert("inst-1".to_string(), instance("A"));
        a.instances.insert("inst-2".to_string(), instance("B"));

        let mut b = AppManifest::default();
        b.instances.insert("inst-2".to_string(), instance("B"));
        b.instances.insert("inst-1".to_string(), instance("A"));

        assert_eq!(
            manifest_fingerprint(&a).expect("fingerprint a"),
            manifest_fingerprint(&b).expect("fingerprint b"),
        );
    }

    #[test]
    fn rebuild_preserves_registered_instance_pending_first_deploy() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        let mut pending = instance("Pending Bot");
        pending.version = "v4.15.0".to_string();
        pending.port = 6185;
        AppManifest::update(&paths, |m| {
            m.instances
                .insert("bot-pending".to_string(), pending.clone());
            Ok(())
        })
        .expect("seed manifest");
        // `instance create` creates the directory before the first deployment.
        fs::create_dir(paths.instance_dir("bot-pending")).expect("create instance dir");
        // Unregistered directories without Core content are still ignored.
        fs::create_dir(paths.instance_dir("stray-dir")).expect("create stray dir");

        let result = rebuild_instance_manifest_from_disk(&paths).expect("rebuild");
        // The user instance plus the always-present built-in `default`.
        assert_eq!(result.instances, 2);

        let loaded = AppManifest::load(&paths).expect("load manifest");
        let kept = loaded.instances.get("bot-pending").expect("kept entry");
        assert_eq!(kept.name, "Pending Bot");
        assert_eq!(kept.version, "v4.15.0");
        assert_eq!(kept.port, 6185);
        assert!(!loaded.instances.contains_key("stray-dir"));

        let builtin = loaded
            .instances
            .get(DEFAULT_INSTANCE_ID)
            .expect("built-in row survives rebuild");
        assert!(builtin.version.is_empty());
        assert_eq!(builtin.name, "Default");
    }

    #[test]
    fn rebuild_normalizes_reserved_dir_names_and_keeps_existing_default() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(temp.path().join("data")).expect("paths");
        paths.ensure_dirs().expect("ensure dirs");

        // Case-variant directory of the built-in instance, deployed.
        fs::create_dir_all(paths.instance_dir("Default").join("core")).expect("core dir");
        fs::write(
            paths
                .instance_dir("Default")
                .join("core")
                .join("pyproject.toml"),
            "[project]\nversion = \"4.2.0\"\n",
        )
        .expect("pyproject");
        // A previous manifest record (e.g. migrated) with a custom name.
        let mut prev = instance("My Migrated Bot");
        prev.version = "v4.1.0".to_string();
        AppManifest::update(&paths, |m| {
            m.instances
                .insert(DEFAULT_INSTANCE_ID.to_string(), prev.clone());
            Ok(())
        })
        .expect("seed manifest");

        let result = rebuild_instance_manifest_from_disk(&paths).expect("rebuild");
        assert_eq!(result.instances, 1);

        let loaded = AppManifest::load(&paths).expect("load manifest");
        assert!(!loaded.instances.contains_key("Default"));
        let builtin = loaded
            .instances
            .get(DEFAULT_INSTANCE_ID)
            .expect("canonical key");
        assert_eq!(builtin.name, "My Migrated Bot");
        assert_eq!(builtin.version, "v4.2.0");
    }

    #[test]
    fn concurrent_change_is_detected_as_conflict() {
        let mut manifest = AppManifest::default();
        manifest
            .instances
            .insert("inst-1".to_string(), instance("A"));
        let before = manifest_fingerprint(&manifest).expect("fingerprint");

        ensure_manifest_unchanged(&before, &manifest).expect("unchanged passes");

        manifest
            .instances
            .insert("inst-2".to_string(), instance("B"));
        let error = ensure_manifest_unchanged(&before, &manifest)
            .expect_err("changed manifest must conflict");
        assert!(error.to_string().contains("Manifest changed while rebuild"));
    }
}
