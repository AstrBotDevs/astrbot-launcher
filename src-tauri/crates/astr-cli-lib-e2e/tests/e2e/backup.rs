//! Backup creation and restoration flows via `astr_cli_lib::ops`.

use std::fs;

use astr_cli_lib::backup::list_backups;
use astr_cli_lib::error::ErrorKind;
use astr_cli_lib::ops::{create_backup_flow, restore_backup_flow, start_instance, stop_instance};

use super::support::{DaemonGuard, TEST_VERSION, TestEnv, seed_builtin_version};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_create_and_restore_roundtrip() {
    let env = TestEnv::new();
    let ctx = env.ctx();
    seed_builtin_version(&ctx.paths);
    let _daemon = DaemonGuard::start(&env).await;
    start_instance(&ctx, "default", true, &mut |_| {})
        .await
        .expect("start default");

    let data_file = env
        .data_dir
        .join("instances")
        .join("default")
        .join("core")
        .join("data")
        .join("custom_note.txt");
    fs::write(&data_file, "original-data").expect("write data file");

    // Backups of a running instance are refused.
    let running_backup = create_backup_flow(&ctx, "default", false).await;
    assert_eq!(
        running_backup.err().map(|e| e.kind()),
        Some(ErrorKind::InstanceRunning)
    );

    stop_instance(&ctx, "default", false, true)
        .await
        .expect("stop default");
    let backup_path = create_backup_flow(&ctx, "default", false)
        .await
        .expect("create backup");

    fs::write(&data_file, "modified-data").expect("modify data file");

    let restored = restore_backup_flow(&ctx, &backup_path)
        .await
        .expect("restore backup");
    assert_eq!(restored.instance_id, "default");
    assert_eq!(restored.version, TEST_VERSION);
    let content = fs::read_to_string(&data_file).expect("read restored file");
    assert_eq!(content, "original-data");

    let list = list_backups(&ctx.paths).expect("list backups");
    assert_eq!(list.len(), 1);
}
