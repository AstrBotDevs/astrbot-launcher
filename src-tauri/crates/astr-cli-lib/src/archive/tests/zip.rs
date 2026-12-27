use std::fs;

use crate::archive::{extract_zip_flat, extract_zip_mapped, parse_entry_rel_path};
use crate::error::ErrorKind;
use crate::progress::VecEventSink;
use crate::sync::lock_mutex_recover;

use super::{write_zip, write_zip_with_symlink};

#[test]
fn zip_flat_strips_single_top_level_dir_and_emits_progress() {
    let temp = tempfile::tempdir().expect("tempdir");
    let zip_path = temp.path().join("core.zip");
    write_zip(
        &zip_path,
        &[
            ("AstrBot/", b""),
            ("AstrBot/main.py", b"print('hi')"),
            ("AstrBot/data/config.json", b"{}"),
        ],
    );
    let dest = temp.path().join("out");
    let sink = VecEventSink::default();

    extract_zip_flat(&zip_path, &dest, Some(&sink)).expect("extract zip flat");

    assert_eq!(
        fs::read_to_string(dest.join("main.py")).expect("read main.py"),
        "print('hi')"
    );
    assert_eq!(
        fs::read_to_string(dest.join("data/config.json")).expect("read config"),
        "{}"
    );
    assert!(!dest.join("AstrBot").exists());

    let events = lock_mutex_recover(&sink.events, "test sink");
    assert!(!events.is_empty());
    assert!(events.first().is_some_and(|e| e.progress.is_none()));
    assert!(events.last().is_some_and(|e| e.progress.is_none()));
    assert!(events.iter().all(|e| e.kind == "deploy" && e.id == "core"));
}

#[test]
fn zip_flat_keeps_multiple_top_level_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let zip_path = temp.path().join("multi.zip");
    write_zip(
        &zip_path,
        &[("root.txt", b"root"), ("dir/nested.txt", b"nested")],
    );
    let dest = temp.path().join("out");

    extract_zip_flat(&zip_path, &dest, None).expect("extract zip flat");

    assert_eq!(
        fs::read_to_string(dest.join("root.txt")).expect("read root"),
        "root"
    );
    assert_eq!(
        fs::read_to_string(dest.join("dir/nested.txt")).expect("read nested"),
        "nested"
    );
}

#[test]
fn zip_mapped_routes_and_skips_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let zip_path = temp.path().join("mapped.zip");
    write_zip(
        &zip_path,
        &[("core/a.txt", b"keep"), ("data/b.txt", b"skip")],
    );
    let dest = temp.path().join("out");
    let dest_for_closure = dest.clone();

    extract_zip_mapped(
        &zip_path,
        &dest,
        move |raw| {
            let rel = parse_entry_rel_path(raw)?;
            if raw.starts_with("core/") {
                Some(dest_for_closure.join("renamed").join(rel))
            } else {
                None
            }
        },
        None,
    )
    .expect("extract mapped");

    assert_eq!(
        fs::read_to_string(dest.join("renamed/core/a.txt")).expect("read routed"),
        "keep"
    );
    assert!(!dest.join("data").exists());
}

#[test]
fn zip_rejects_traversal_absolute_and_drive_paths() {
    for bad_name in [
        "../evil.txt",
        "pkg/../../evil.txt",
        "/abs.txt",
        "C:/evil.txt",
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let zip_path = temp.path().join("bad.zip");
        write_zip(&zip_path, &[(bad_name, b"evil")]);
        let dest = temp.path().join("out");

        let flat_err = extract_zip_flat(&zip_path, &dest, None)
            .expect_err("flat extraction should reject unsafe path");
        assert_eq!(flat_err.kind(), ErrorKind::Io);

        // Even skipped entries must have safe names.
        let mapped_err = extract_zip_mapped(&zip_path, &dest, |_| None, None)
            .expect_err("mapped extraction should reject unsafe path");
        assert_eq!(mapped_err.kind(), ErrorKind::Io);
        assert!(!temp.path().join("evil.txt").exists());
    }
}

#[test]
fn zip_rejects_destination_resolver_escaping_dest_dir() {
    let temp = tempfile::tempdir().expect("tempdir");
    let zip_path = temp.path().join("escape.zip");
    write_zip(&zip_path, &[("safe.txt", b"data")]);
    let dest = temp.path().join("out");
    let outside = temp.path().join("outside.txt");

    let err = extract_zip_mapped(&zip_path, &dest, |_| Some(outside.clone()), None)
        .expect_err("resolver escaping dest_dir must fail");
    assert_eq!(err.kind(), ErrorKind::Io);
    assert!(!outside.exists());
}

#[test]
fn zip_overwrites_existing_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let zip_path = temp.path().join("overwrite.zip");
    write_zip(&zip_path, &[("pkg/main.py", b"new")]);
    let dest = temp.path().join("out");
    fs::create_dir_all(&dest).expect("create dest");
    fs::write(dest.join("main.py"), b"old content that is much longer").expect("seed old file");

    extract_zip_flat(&zip_path, &dest, None).expect("extract zip");

    assert_eq!(
        fs::read(dest.join("main.py")).expect("read main.py"),
        b"new"
    );
}

#[test]
fn zip_symlink_validation_and_extraction() {
    let temp = tempfile::tempdir().expect("tempdir");
    let bad_zip = temp.path().join("bad_link.zip");
    write_zip_with_symlink(
        &bad_zip,
        &[("pkg/target.txt", b"hi")],
        "pkg/bad",
        "../../outside",
    );
    let dest = temp.path().join("bad_out");
    assert!(extract_zip_flat(&bad_zip, &dest, None).is_err());

    if !super::symlinks_supported() {
        return;
    }

    let good_zip = temp.path().join("good_link.zip");
    write_zip_with_symlink(
        &good_zip,
        &[("pkg/target.txt", b"linked-content")],
        "pkg/link.txt",
        "target.txt",
    );
    let good_dest = temp.path().join("good_out");
    extract_zip_flat(&good_zip, &good_dest, None).expect("extract zip symlink");
    assert_eq!(
        fs::read_to_string(good_dest.join("link.txt")).expect("read symlink"),
        "linked-content"
    );
}
