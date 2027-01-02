#![allow(clippy::expect_used)]

use super::super::storage::digest;
#[cfg(unix)]
use super::write_private;
use super::{Endpoint, Registration, read, runner_address};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn plan(
    path: PathBuf,
    bytes: Option<Vec<u8>>,
    root: &Path,
    report: &serde_json::Value,
) -> astr_cli_lib::error::Result<Registration> {
    super::plan(path, bytes, root, report, true, None)
}

#[test]
fn fresh_configuration_uses_real_schema_and_minimal_grants() {
    let temp = tempfile::tempdir().expect("directory");
    let root = temp.path();
    let file = root.join("sdk_bridge_external.json");
    let schema = root.join("config.schema.json");
    fs::write(&schema, "{}").expect("schema");
    let report = json!({"plugin_id":"alice/demo","name":"demo","version":"1.0.0",
            "required":["models.inspect","models.chat"],"optional":["message.send"]});
    let new = plan(file.clone(), None, root, &report).expect("plan");
    assert!(!file.exists());
    let updated = new.updated.as_ref().expect("changed");
    let slot = &updated["plugins"][0];
    assert_eq!(slot["capabilities"], json!(["models.chat"]));
    assert_eq!(
        slot["config_schema_path"],
        json!(format!("sdk_bridge_schemas/{}.json", digest(&[b"{}"])))
    );
    assert_eq!(new.token.as_deref().expect("generated token").len(), 64);
    assert_eq!(slot["url"], "ws://127.0.0.1:6196");
    assert_eq!(new.endpoint.url(), "ws://127.0.0.1:6196");
    new.save(root, updated).expect("save");
    let copy = root.join(slot["config_schema_path"].as_str().expect("schema copy"));
    assert_eq!(fs::read(&copy).expect("copy"), b"{}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&file).expect("stat").permissions().mode() & 0o077,
            0
        );
    }
    let same = plan(
        file.clone(),
        read(root, &file).expect("read"),
        root,
        &report,
    )
    .expect("repeat");
    assert_eq!(same.token, new.token);
    assert!(!same.changed());

    let before = fs::read(&file).expect("before");
    fs::write(&schema, r#"{"option":{"type":"string"}}"#).expect("edit");
    let next = plan(file.clone(), Some(before.clone()), root, &report).expect("edit plan");
    let updated = next.updated.as_ref().expect("schema changed");
    next.save(root, updated).expect("apply change");
    assert_eq!(next.token, new.token);
    assert_eq!(fs::read(&copy).expect("old copy"), b"{}");
    let backup = root
        .join("sdk_bridge_backups")
        .join(format!("{}.json", digest(&[&before])));
    assert_eq!(fs::read(&backup).expect("backup"), before);
    let after = fs::read(&file).expect("after");
    assert_ne!(before, after);
    assert!(next.save(root, updated).is_err());
    assert_eq!(fs::read(&file).expect("unchanged"), after);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for path in [backup, copy] {
            assert_eq!(
                fs::metadata(path).expect("stat").permissions().mode() & 0o077,
                0
            );
        }
    }
}

#[test]
fn merge_preserves_existing_token_grants_and_unrelated_entries() {
    let temp = tempfile::tempdir().expect("directory");
    let original = json!({"listen":"127.0.0.1:7777","unrelated":true,"plugins":[
            {"name":"other","plugin_id":"bob/other","token":"other-key"},
            {"name":"my-slot","plugin_id":"alice/demo","token":"existing","custom":true,"capabilities":["agent.run"]}]});
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":["models.chat"]});
    let result = plan(
        temp.path().join("slots"),
        Some(original.to_string().into_bytes()),
        temp.path(),
        &report,
    )
    .expect("plan");
    assert_eq!(result.name, "my-slot");
    assert_eq!(result.token.as_deref(), Some("existing"));
    assert_eq!(result.endpoint.url(), "ws://127.0.0.1:7777");
    let mut expected = original;
    expected["plugins"][1]["capabilities"] = json!(["agent.run", "models.chat"]);
    assert_eq!(result.updated, Some(expected));
}

#[test]
fn fresh_registration_never_reuses_another_installations_configuration() {
    let temp = tempfile::tempdir().expect("directory");
    let root = temp.path();
    let file = root.join("slots");
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":[]});
    let new = plan(file.clone(), None, root, &report).expect("plan");
    fs::write(root.join("demo_config.json"), "{}").expect("prior settings");
    assert!(new.save(root, new.updated.as_ref().expect("slot")).is_err());
    assert!(!file.exists());
    assert!(plan(file.clone(), None, root, &report).is_err());

    // A preexisting slot already owns its settings. A null URL is equivalent
    // to a missing URL in Core's ExternalRunner.
    let old =
        json!({"plugins":[{"name":"demo","plugin_id":"alice/demo","token":"previous","url":null}]});
    let current = plan(file, Some(old.to_string().into_bytes()), root, &report)
        .expect("existing legacy slot");
    assert!(matches!(current.endpoint, Endpoint::Connect(_)));
    assert!(!current.changed());
}

#[test]
fn ambiguous_malformed_or_remote_registration_is_never_repaired_implicitly() {
    let temp = tempfile::tempdir().expect("directory");
    for config in [
        json!({"plugins":[{"name":"demo","plugin_id":"bob/demo","token":"secret"}]}),
        json!({"listen":"example.org:6195","plugins":[{"name":"demo","plugin_id":"alice/demo","token":"secret"}]}),
        json!({"plugins":[{"name":"demo","plugin_id":"alice/demo","url":"ws://example.org:6195"}]}),
        json!({"plugins":[{"name":"other","plugin_id":"bob/demo","token":"secret"},
                {"name":"demo","plugin_id":"alice/demo","token":"secret"}]}),
        json!({"plugins":[{"name":"first","plugin_id":"alice/demo","token":"secret"},
                {"name":"second","plugin_id":"alice/demo","token":"another"}]}),
        json!({"plugins":[{"name":"other","plugin_id":"bob/other","token":"secret"},
                {"name":"other","plugin_id":"alice/demo","token":"another"}]}),
        json!({"plugins":"secret"}),
    ] {
        let report = json!({"plugin_id":"alice/demo","name":"demo","required":[]});
        let result = plan(
            temp.path().join("slots"),
            Some(config.to_string().into_bytes()),
            temp.path(),
            &report,
        );
        assert!(
            !result
                .err()
                .expect("invalid")
                .to_string()
                .contains("secret")
        );
    }
}

#[test]
fn registered_schema_must_match_but_is_never_overwritten() {
    let temp = tempfile::tempdir().expect("directory");
    let root = temp.path();
    let config = root.join("config");
    fs::create_dir(&config).expect("config");
    fs::write(root.join("config.schema.json"), "{}").expect("project schema");
    let registered = config.join("demo.json");
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":[]});
    let original = json!({"plugins":[{"name":"demo","plugin_id":"alice/demo","token":"secret","config_schema_path":"demo.json"}]});
    let inspect = || {
        plan(
            config.join("slots"),
            Some(original.to_string().into_bytes()),
            root,
            &report,
        )
    };
    assert!(inspect().is_err());
    fs::write(&registered, "{  }").expect("saved schema");
    assert!(!inspect().expect("valid copy").changed());
    fs::write(&registered, r#"{"another":{}}"#).expect("different schema");
    assert!(inspect().is_err());
    assert_eq!(
        fs::read_to_string(registered).expect("unchanged"),
        r#"{"another":{}}"#
    );
}

#[cfg(unix)]
#[test]
fn links_under_managed_data_cannot_redirect_credentials() {
    let temp = tempfile::tempdir().expect("directory");
    let other = tempfile::tempdir().expect("other directory");
    let link = temp.path().join("config");
    std::os::unix::fs::symlink(other.path(), &link).expect("link");
    let file = link.join("slots");
    assert!(read(temp.path(), &file).is_err());
    assert!(write_private(temp.path(), &file, &json!({})).is_err());
    assert!(!other.path().join("slots").exists());
}

#[test]
fn privileged_grants_require_preexisting_slot_and_matching_host_policy() {
    let temp = tempfile::tempdir().expect("directory");
    let root = temp.path();
    let file = root.join("sdk_bridge_external.json");
    let policy = root.join("sdk_bridge_grants.json");
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":["plugin.reload"]});
    let original = json!({"plugins":[{"name":"demo","plugin_id":"alice/demo","token":"secret","capabilities":["plugin.reload"]}]});
    let inspect = || {
        plan(
            file.clone(),
            Some(original.to_string().into_bytes()),
            root,
            &report,
        )
    };
    assert!(inspect().is_err());
    for (installation, target, valid) in [
        ("other", "bob/other", false),
        ("demo", "alice/demo", false),
        ("demo", "nobody", false),
        ("demo", "bob/other", true),
    ] {
        fs::write(
            &policy,
            json!({"alice/demo":{"installation":installation,"plugin.reload":[target]}})
                .to_string(),
        )
        .expect("policy");
        assert_eq!(inspect().is_ok(), valid);
        assert!(plan(file.clone(), None, root, &report).is_err());
    }
}

#[test]
fn schema_edits_during_consent_or_collision_leave_registration_untouched() {
    let temp = tempfile::tempdir().expect("directory");
    let root = temp.path();
    let file = root.join("sdk_bridge_external.json");
    let schema = root.join("config.schema.json");
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":[]});
    fs::write(&schema, "{}").expect("schema");
    let new = plan(file.clone(), None, root, &report).expect("plan");
    let updated = new.updated.as_ref().expect("changed");
    fs::write(&schema, "{ }").expect("edit");
    assert!(new.save(root, updated).is_err());
    assert!(!file.exists());
    fs::write(&schema, "{}").expect("restore");
    let copy = root.join(
        updated["plugins"][0]["config_schema_path"]
            .as_str()
            .expect("path"),
    );
    fs::create_dir_all(copy.parent().expect("parent")).expect("directory");
    fs::write(&copy, "untouched").expect("conflict");
    assert!(new.save(root, updated).is_err());
    assert_eq!(fs::read(&copy).expect("original"), b"untouched");
    assert!(!file.exists());
}

#[test]
fn unknown_capabilities_are_not_implicitly_saved() {
    let temp = tempfile::tempdir().expect("directory");
    let root = temp.path();
    let file = root.join("sdk_bridge_external.json");
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":["llm.generate"]});
    assert!(plan(file.clone(), None, root, &report).is_err());
    assert!(!file.exists());
}

#[test]
fn managed_listener_rejects_non_loopback_and_credentials() {
    for raw in [
        "ws://example.org:6195",
        "ws://0.0.0.0:6196",
        "ws://[::]:6196",
        "ws://127.0.0.1.example.org:6195",
        "https://127.0.0.1:6196",
        "wss://127.0.0.1:6196",
        "ws://secret@127.0.0.1:6195",
        "ws://localhost:6195?token=secret",
        "ws://localhost:6195/secret",
        "ws://localhost:6195#secret",
        "ws://localhost:0",
    ] {
        let error = runner_address(raw).expect_err("unsafe URL");
        assert!(!error.to_string().contains("secret"));
    }
    assert_eq!(
        runner_address("ws://[::1]:6196").expect("ipv6").to_string(),
        "[::1]:6196"
    );
    assert_eq!(
        runner_address("ws://localhost:6196/")
            .expect("v4")
            .to_string(),
        "127.0.0.1:6196"
    );
}

#[test]
fn existing_forward_url_controls_binding_and_authentication() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let root = temp.path();
    let file = root.join("slots");
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":[]});
    let inspect = |port, original: &serde_json::Value| {
        super::plan(
            file.clone(),
            Some(original.to_string().into_bytes()),
            root,
            &report,
            true,
            port,
        )
    };
    let mut original = json!({"plugins":[
        {"name":"other","plugin_id":"bob/other","url":"wss://example.org/plugin","token":""},
        {"name":"demo","plugin_id":"alice/demo","url":"ws://[::1]:7778"}]});
    let registered = inspect(None, &original).expect("token optional");
    assert_eq!(registered.endpoint.url(), "ws://[::1]:7778");
    assert!(registered.token.is_none());
    assert!(!registered.changed());
    assert!(inspect(Some(7779), &original).is_err());
    original["plugins"][1]["token"] = json!("");
    assert!(
        inspect(Some(7778), &original)
            .expect("empty token")
            .token
            .is_none()
    );
    original["plugins"][1]["token"] = json!("existing");
    let registered = inspect(Some(7778), &original).expect("token");
    assert_eq!(registered.token.as_deref(), Some("existing"));
    assert!(!registered.changed());
    original["plugins"][0]["url"] = json!("ws://[::1]:7778");
    assert!(inspect(None, &original).is_err());
    assert!(!file.exists());
}

#[test]
fn fresh_forward_and_legacy_deployments_use_different_core_contracts() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let root = temp.path();
    let report = json!({"plugin_id":"alice/demo","name":"demo","required":[]});
    let inspect = |supports_url, port| {
        super::plan(root.join("slots"), None, root, &report, supports_url, port)
    };
    let registration = inspect(true, Some(8765)).expect("custom listener");
    assert!(matches!(registration.endpoint, Endpoint::Listen(_)));
    assert_eq!(
        registration.updated.expect("slot")["plugins"][0]["url"],
        "ws://127.0.0.1:8765"
    );
    let legacy = inspect(false, None).expect("legacy");
    assert!(matches!(legacy.endpoint, Endpoint::Connect(_)));
    assert_eq!(legacy.endpoint.url(), "ws://127.0.0.1:6195");
    assert!(
        legacy.updated.expect("slot")["plugins"][0]
            .get("url")
            .is_none()
    );
    assert!(inspect(false, Some(8765)).is_err());
}
