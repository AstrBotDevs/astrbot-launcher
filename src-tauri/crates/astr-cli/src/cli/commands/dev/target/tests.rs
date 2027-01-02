#![allow(clippy::expect_used)]

use super::{
    CliContext, Endpoint, OutputFormat, dashboard_state, resolve, runtime_state, validate_token,
};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

#[tokio::test]
async fn standalone_uses_loopback_without_instance_lookup_or_binding() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let ctx = CliContext::new(Some(tmp.path()), OutputFormat::Json, false, false).expect("context");
    for (port, expected) in [(None, "127.0.0.1:6196"), (Some(7000), "127.0.0.1:7000")] {
        let target = resolve(&ctx, tmp.path(), &json!({}), None, port)
            .await
            .expect("listen");
        let Endpoint::Listen(address) = target.endpoint else {
            panic!("unexpected dial")
        };
        assert_eq!(address.to_string(), expected);
        assert!(target.instance.is_none());
        target.on_listening(&ctx).await.expect("no launch");
    }
    assert!(!ctx.paths.root().join("dev/bindings").exists());
    assert!(
        resolve(&ctx, tmp.path(), &json!({}), None, Some(0))
            .await
            .is_err()
    );
}

#[test]
fn invalid_tokens_are_not_echoed() {
    for token in ["a b", "secret\n", "secret⭐"] {
        let err = validate_token(token).expect_err("invalid token");
        assert!(!err.to_string().contains("secret"));
    }
}

#[tokio::test]
async fn auth_failures_do_not_leak_dashboard_errors_or_look_ready() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listen");
    let port = server.local_addr().expect("address").port();
    let handler = tokio::spawn(async move {
        let (mut socket, _) = server.accept().await.expect("accept");
        let mut buffer = [0; 1024];
        let n = socket.read(&mut buffer).await.expect("read request");
        assert!(
            String::from_utf8_lossy(&buffer[..n]).starts_with("GET /api/v1/plugins/demo/runtime ")
        );
        socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n{\"data\":{\"state\":\"ready\"},\"error\":\"secret\"}")
            .await.expect("write response");
    });
    assert_eq!(dashboard_state(port, "private", "demo").await, None);
    handler.await.expect("serve HTTP");
    assert_eq!(
        runtime_state(&json!({"data":{"state":"ready","runner":{"transport":"websocket"}}}))
            .as_deref(),
        Some("ready")
    );
    assert_eq!(runtime_state(&json!({"data":{"state":"secret"}})), None);
    assert_eq!(
        runtime_state(&json!({"data":{"state":"ready","runner":{"transport":"stdio"}}})),
        None
    );
}

#[tokio::test]
async fn non_interactive_does_not_write_or_start_stopped_instance() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let ctx = CliContext::new(Some(tmp.path()), OutputFormat::Json, true, false).expect("context");
    let root = tmp.path().join("plugin");
    std::fs::create_dir(&root).expect("project");
    let report = json!({"plugin_id":"author/demo","name":"demo","required":[]});
    let error = resolve(&ctx, &root, &report, Some("default"), None)
        .await
        .err()
        .expect("instance stopped");
    assert_eq!(
        error.kind(),
        astr_cli_lib::error::ErrorKind::InstanceNotRunning
    );
    assert!(!ctx.paths.instance_core_dir("default").exists());
}

#[tokio::test]
async fn deployed_bridge_selects_the_transport() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let ctx = CliContext::new(Some(tmp.path()), OutputFormat::Json, false, false).expect("context");
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":[]});
    let bridge = ctx
        .paths
        .instance_core_dir("default")
        .join("astrbot/core/star/sdk_bridge");
    let prepare = || super::registration::prepare(&ctx, "default", tmp.path(), &report, None);
    assert!(prepare().is_err());
    std::fs::create_dir_all(&bridge).expect("bridge");
    std::fs::write(bridge.join("ws_listener.py"), "").expect("legacy listener");
    assert!(matches!(
        prepare().expect("legacy").endpoint,
        Endpoint::Connect(_)
    ));
    std::fs::write(bridge.join("pairing.py"), "").expect("pairing");
    assert!(matches!(
        prepare().expect("new").endpoint,
        Endpoint::Listen(_)
    ));
}
