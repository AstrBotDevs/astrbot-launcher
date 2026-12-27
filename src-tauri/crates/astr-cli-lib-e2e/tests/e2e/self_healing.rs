//! Automatic latest-version resolution, SHA-256 verification, and corrupted
//! archive re-download / repair flows.

use std::fs;

use astr_cli_lib::config::AppManifest;
use astr_cli_lib::instance::crud::CreateInstanceOptions;
use astr_cli_lib::instance::types::{InstanceState, RepairPreserveScope};
use astr_cli_lib::ops::{
    create_instance, delete_instance_flow, repair_instance_flow, start_instance, stop_instance,
};

use super::support::{DaemonGuard, MockReleaseServer, TEST_VERSION, TestEnv, sha256_hex};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instance_create_auto_downloads_latest_and_redownloads_on_corruption() {
    let server = MockReleaseServer::start();
    let env = TestEnv::empty_with_proxy(server.base_url());
    let ctx = env.ctx();
    let _daemon = DaemonGuard::start(&env).await;

    // 1. No version specified and zero locally installed versions: must fetch
    //    the latest stable release and download it.
    create_instance(
        &ctx,
        CreateInstanceOptions {
            id: Some("bot-dl".to_string()),
            name: "E2E Auto Latest".to_string(),
            version: String::new(),
            host: "127.0.0.1".to_string(),
            port: 0,
        },
    )
    .await
    .expect("create bot-dl with auto latest");
    assert_eq!(server.core_zip_download_count(), 1);

    let manifest = AppManifest::load(&ctx.paths).expect("load manifest");
    assert_eq!(manifest.installed_versions.len(), 1);
    let recorded_sha = manifest.installed_versions[0]
        .sha256
        .as_deref()
        .expect("recorded sha256");
    assert_eq!(recorded_sha.len(), 64);

    let zip_path = env
        .data_dir
        .join("versions")
        .join(format!("{TEST_VERSION}.zip"));
    let disk_sha = sha256_hex(&fs::read(&zip_path).expect("read cached zip"));
    assert_eq!(recorded_sha, disk_sha);

    // 2. Creating another instance on the same version reuses the verified archive.
    create_instance(
        &ctx,
        CreateInstanceOptions {
            id: Some("bot-b".to_string()),
            name: "E2E B".to_string(),
            version: TEST_VERSION.to_string(),
            host: "127.0.0.1".to_string(),
            port: 0,
        },
    )
    .await
    .expect("create bot-b");
    assert_eq!(server.core_zip_download_count(), 1);

    // 3. Corrupt the cached zip on disk: repair detects the SHA-256 mismatch and re-downloads.
    fs::write(&zip_path, b"corrupted-on-disk").expect("corrupt cached zip");
    repair_instance_flow(&ctx, "bot-dl", RepairPreserveScope::DataDirectory)
        .await
        .expect("repair corrupted zip");
    assert_eq!(server.core_zip_download_count(), 2);

    let started = start_instance(&ctx, "bot-dl", true, &mut |_| {})
        .await
        .expect("start bot-dl");
    assert_eq!(started.state, InstanceState::Running);
    stop_instance(&ctx, "bot-dl", false, true)
        .await
        .expect("stop bot-dl");

    // 4. A truncated fresh download triggers one automatic re-download retry.
    delete_instance_flow(&ctx, "bot-b")
        .await
        .expect("delete bot-b");
    fs::remove_dir_all(env.data_dir.join("instances/bot-dl/core")).expect("remove core dir");
    fs::remove_file(&zip_path).expect("remove cached zip");
    server.corrupt_next_core_zip();
    repair_instance_flow(&ctx, "bot-dl", RepairPreserveScope::DataDirectory)
        .await
        .expect("repair truncated download");
    assert_eq!(server.core_zip_download_count(), 4);

    let restarted = start_instance(&ctx, "bot-dl", true, &mut |_| {})
        .await
        .expect("restart bot-dl");
    assert_eq!(restarted.state, InstanceState::Running);
    stop_instance(&ctx, "bot-dl", false, true)
        .await
        .expect("stop bot-dl");
    delete_instance_flow(&ctx, "bot-dl")
        .await
        .expect("delete bot-dl");
}
