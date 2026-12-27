//! In-place legacy Launcher v0.3.x data migration tests (library-only).

use std::fs;
use std::io::Write as _;
use std::path::Path;

use astr_cli_lib::config::{AppConfig, AppManifest};
use astr_cli_lib::migration::{IMPORT_MARKER_FILE, ImportStatus, import_launcher_data};
use astr_cli_lib::paths::Paths;
use astr_cli_lib::runtime::desired::load_desired_running;
use redb::{Database, TableDefinition};

use super::support::TestEnv;

const CONFIG_TABLE: TableDefinition<u8, &[u8]> = TableDefinition::new("app_config");
const MANIFEST_TABLE: TableDefinition<u8, &[u8]> = TableDefinition::new("app_manifest");

fn write_redb(root: &Path, config: &serde_json::Value, manifest: &serde_json::Value) -> Vec<u8> {
    let db_path = root.join("data.redb");
    let db = Database::create(&db_path).expect("create fixture data.redb");
    let txn = db.begin_write().expect("begin write");
    {
        let mut cfg = txn.open_table(CONFIG_TABLE).expect("open config table");
        cfg.insert(0u8, config.to_string().as_bytes())
            .expect("insert config");
        let mut man = txn.open_table(MANIFEST_TABLE).expect("open manifest table");
        man.insert(0u8, manifest.to_string().as_bytes())
            .expect("insert manifest");
    }
    txn.commit().expect("commit fixture");
    drop(db);
    fs::read(&db_path).expect("read fixture bytes")
}

fn write_legacy_backup(dir: &Path, filename: &str, instance_id: &str) {
    let file = fs::File::create(dir.join(filename)).expect("create backup zip");
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    // Legacy v0.3.x backup.toml has no `format_version` field.
    let metadata = format!(
        r#"created_at = "2026-01-01T00:00:00Z"
instance_name = "Default"
instance_id = "{instance_id}"
version = "v4.15.0"
includes_data = true
arch_target = ""
"#
    );
    zip.start_file("backup.toml", opts).expect("start toml");
    zip.write_all(metadata.as_bytes()).expect("write toml");
    zip.start_file("data/cmd_config.json", opts)
        .expect("start cfg");
    zip.write_all(b"{}").expect("write cfg");
    zip.finish().expect("finish zip");
}

#[test]
fn no_legacy_data_writes_marker_without_creating_redb() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("empty-launcher");
    fs::create_dir_all(&root).expect("mkdir");
    let paths = Paths::new(root.clone()).expect("paths");

    assert!(!paths.root().join(IMPORT_MARKER_FILE).is_file());
    let report = import_launcher_data(&paths).expect("first import");
    assert_eq!(report.status, ImportStatus::AlreadyImported);
    assert!(paths.root().join(IMPORT_MARKER_FILE).is_file());
    assert!(!root.join("data.redb").exists());
    assert!(!root.join("manifest.json").exists());

    let second = import_launcher_data(&paths).expect("second import");
    assert_eq!(second.status, ImportStatus::AlreadyImported);
}

#[test]
fn redb_import_preserves_fields_backups_and_is_idempotent() {
    let env = TestEnv::new();
    let root = &env.data_dir;
    let paths = env.paths();
    // A genuine v0.3.16 directory stores config/manifest in `data.redb`, not
    // in CLI `config.toml` / `manifest.json`.
    fs::remove_file(root.join("config.toml")).expect("remove staged cli config");
    fs::remove_file(root.join("manifest.json")).expect("remove staged cli manifest");

    let config = serde_json::json!({
        "mainland_acceleration": false,
        "github_proxy": "https://gh-proxy.example",
        "proxy_url": "127.0.0.1",
        "proxy_port": "7890",
        "proxy_username": "user",
        "proxy_password": "pass",
        "pypi_mirror": "https://pypi.tuna.tsinghua.edu.cn/simple",
        "nodejs_mirror": "https://npmmirror.com/mirrors/node",
        "npm_registry": "https://registry.npmmirror.com",
        "use_uv_for_deps": true,
        "close_to_tray": false,
        "autostart_minimize_to_tray": true,
        "check_instance_update": false,
        "persist_instance_state": true,
        "ignore_external_path": true,
        "use_short_instance_id": true,
        "lock_check_extension_whitelist": true,
        "theme_preference": "dark"
    });
    let manifest = serde_json::json!({
        "instances": {
            "default": {
                "name": "Main Bot",
                "version": "v4.15.0",
                "host": "127.0.0.1",
                "port": 6185,
                "created_at": "2025-12-01T08:00:00Z",
                "check_update_enabled": false
            },
            "bot2": {
                "name": "Second Bot",
                "version": "v4.15.0",
                "host": "0.0.0.0",
                "port": 6190,
                "created_at": "2025-12-02T08:00:00Z",
                "check_update_enabled": true
            }
        },
        "installed_versions": [{ "version": "v4.15.0", "zip_path": "versions/v4.15.0.zip" }],
        "tracked_instances_snapshot": ["default", "ghost-instance"]
    });
    let original_redb = write_redb(root, &config, &manifest);

    let backups_dir = root.join("backups");
    fs::create_dir_all(&backups_dir).expect("mkdir backups");
    write_legacy_backup(&backups_dir, "default-20260101_120000.zip", "default");
    fs::write(backups_dir.join("broken.zip"), b"not a zip").expect("write broken zip");

    let report = import_launcher_data(&paths).expect("import");
    assert_eq!(report.status, ImportStatus::Imported, "{report:?}");
    assert_eq!(report.instances_imported, 2);
    assert_eq!(report.versions_imported, 1);
    assert_eq!(report.backups_found, 2);
    assert_eq!(report.corrupted_backups, vec!["broken.zip".to_string()]);
    assert_eq!(
        fs::read(root.join("data.redb")).expect("read redb"),
        original_redb,
        "original data.redb must remain byte-for-byte untouched"
    );

    let loaded_cfg = AppConfig::load(&paths).expect("load config.toml");
    assert_eq!(loaded_cfg.github_proxy, "https://gh-proxy.example");
    assert_eq!(loaded_cfg.proxy_port, "7890");
    assert_eq!(loaded_cfg.proxy_password, "pass");
    assert_eq!(
        loaded_cfg.pypi_mirror,
        "https://pypi.tuna.tsinghua.edu.cn/simple"
    );
    assert!(!loaded_cfg.check_instance_update);
    assert!(loaded_cfg.ignore_external_path);
    assert!(loaded_cfg.use_short_instance_id);
    assert!(loaded_cfg.lock_check_extension_whitelist);
    let raw_cfg = fs::read_to_string(root.join("config.toml")).expect("read config.toml");
    assert!(!raw_cfg.contains("use_uv_for_deps"));

    let loaded_manifest = AppManifest::load(&paths).expect("load manifest.json");
    assert_eq!(loaded_manifest.instances.len(), 2);
    let main = &loaded_manifest.instances["default"];
    assert_eq!(main.name, "Main Bot");
    assert_eq!(main.port, 6185);
    assert!(!main.check_update_enabled);
    assert_eq!(loaded_manifest.instances["bot2"].host, "0.0.0.0");
    // Both the manifest entry and the manually placed `v4.15.0-e2e.zip` from
    // the fixture are preserved in `installed_versions`.
    assert_eq!(loaded_manifest.installed_versions.len(), 2);
    let imported_v = loaded_manifest
        .installed_versions
        .iter()
        .find(|v| v.version == "v4.15.0")
        .expect("v4.15.0 imported");
    assert_eq!(imported_v.sha256, None);

    let desktop: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join("desktop.json")).expect("read desktop.json"),
    )
    .expect("parse desktop.json");
    assert_eq!(desktop["theme_preference"], "dark");
    assert_eq!(desktop["close_to_tray"], false);
    assert_eq!(desktop["autostart_minimize_to_tray"], true);
    assert_eq!(desktop["persist_instance_state"], true);

    let desired = load_desired_running(&paths);
    assert_eq!(
        desired.into_iter().collect::<Vec<_>>(),
        vec!["default".to_string()]
    );

    // Idempotency: a second run must not clobber post-import CLI changes.
    AppConfig::update(&paths, |c| {
        c.github_proxy = "https://changed-after-import.example".to_string();
        Ok(())
    })
    .expect("update config");
    let second = import_launcher_data(&paths).expect("second import");
    assert_eq!(second.status, ImportStatus::AlreadyImported);
    assert_eq!(
        AppConfig::load(&paths).expect("reload").github_proxy,
        "https://changed-after-import.example"
    );
}

#[test]
fn legacy_toml_fallback_migrates_python_dirs_and_pyvenv_cfg() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("toml-launcher");
    fs::create_dir_all(root.join("compat_python")).expect("mkdir compat_python");
    fs::write(root.join("compat_python/python.exe"), b"dummy").expect("write exe");
    let venv_dir = root.join("instances/old/venv");
    fs::create_dir_all(&venv_dir).expect("mkdir venv");
    let legacy_py = root
        .join("compat_python")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(
        venv_dir.join("pyvenv.cfg"),
        format!("home = {legacy_py}\nversion = 3.10.11\n"),
    )
    .expect("write pyvenv.cfg");

    fs::write(
        root.join("config.toml"),
        r#"
close_to_tray = true
persist_instance_state = true
tracked_instances_snapshot = ["old"]
theme_preference = "light"
pypi_mirror = "https://mirrors.aliyun.com/pypi/simple"

[instances.old]
name = "Old Bot"
version = "v4.10.0"
port = 6185

[[installed_versions]]
version = "v4.10.0"
zip_path = "versions/v4.10.0.zip"
"#,
    )
    .expect("write legacy config.toml");

    let paths = Paths::new(root.clone()).expect("paths");
    let report = import_launcher_data(&paths).expect("import");
    assert_eq!(report.status, ImportStatus::Imported, "{report:?}");
    assert!(root.join("components/python/py310/python.exe").is_file());
    assert!(!root.join("compat_python").exists());

    let cfg = fs::read_to_string(venv_dir.join("pyvenv.cfg")).expect("read pyvenv.cfg");
    let expected_home = root
        .join("components/python/py310")
        .canonicalize()
        .expect("canonical py310")
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(str::to_string)
        .unwrap_or_else(|| {
            root.join("components/python/py310")
                .to_string_lossy()
                .into_owned()
        })
        .replace('\\', "/");
    let normalized_cfg = cfg.replace('\\', "/");
    assert!(
        normalized_cfg.contains(&expected_home),
        "pyvenv.cfg should point to py310: {cfg}"
    );

    let manifest = AppManifest::load(&paths).expect("manifest");
    assert_eq!(manifest.instances["old"].version, "v4.10.0");
    assert_eq!(
        load_desired_running(&paths).into_iter().collect::<Vec<_>>(),
        vec!["old".to_string()]
    );
}

/// A first import attempt that crashed after writing native state (marker
/// missing) must be retried safely: rows already on disk always win, and the
/// remaining legacy rows are still imported.
#[test]
fn retry_after_interrupted_import_preserves_existing_rows() {
    let env = TestEnv::new();
    let root = &env.data_dir;
    let paths = env.paths();

    // Native state left behind by the interrupted attempt.
    AppConfig::update(&paths, |c| {
        c.pypi_mirror = "https://cli-mirror.example/simple".to_string();
        Ok(())
    })
    .expect("write cli config");
    let mut cli_manifest = AppManifest::default();
    cli_manifest.instances.insert(
        "default".to_string(),
        astr_cli_lib::config::InstanceConfig {
            name: "CLI Bot".to_string(),
            version: "v4.16.0".to_string(),
            host: "127.0.0.1".to_string(),
            port: 7000,
            check_update_enabled: true,
        },
    );
    cli_manifest
        .save_locked(&paths)
        .expect("write cli manifest");

    let legacy_cfg = serde_json::json!({
        "pypi_mirror": "https://legacy-mirror.example/simple",
        "close_to_tray": true
    });
    let legacy_manifest = serde_json::json!({
        "instances": {
            "default": {
                "name": "Legacy Bot",
                "version": "v4.15.0",
                "port": 6185
            },
            "legacy-only": {
                "name": "Legacy Only",
                "version": "v4.15.0",
                "port": 6186
            }
        }
    });
    write_redb(root, &legacy_cfg, &legacy_manifest);

    let report = import_launcher_data(&paths).expect("import");
    assert_eq!(report.status, ImportStatus::Imported, "{report:?}");

    // Existing native entries win; the not-yet-imported legacy row is added.
    let merged = AppManifest::load(&paths).expect("merged manifest");
    assert_eq!(merged.instances["default"].name, "CLI Bot");
    assert_eq!(merged.instances["default"].version, "v4.16.0");
    assert_eq!(merged.instances["legacy-only"].name, "Legacy Only");
    assert_eq!(
        AppConfig::load(&paths).expect("cli config").pypi_mirror,
        "https://cli-mirror.example/simple"
    );
}
