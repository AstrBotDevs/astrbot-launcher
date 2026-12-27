use std::fs;

use crate::archive::{extract_tar_gz_flat, extract_tar_gz_mapped, parse_entry_rel_path};
use crate::error::ErrorKind;
use crate::progress::VecEventSink;
use crate::sync::lock_mutex_recover;

use super::{RawTarEntry, symlinks_supported, write_tar_gz};

#[test]
fn tar_gz_flat_strips_single_top_level_dir_and_emits_progress() {
    let temp = tempfile::tempdir().expect("tempdir");
    let tar_path = temp.path().join("core.tar.gz");
    write_tar_gz(
        &tar_path,
        &[
            (b"pkg/", b"", b'5', b""),
            (b"pkg/main.py", b"", b'0', b"print('hi')"),
            (b"pkg/data/config.json", b"", b'0', b"{}"),
        ],
    );
    let dest = temp.path().join("out");
    let sink = VecEventSink::default();

    extract_tar_gz_flat(&tar_path, &dest, Some(&sink)).expect("extract tar.gz flat");

    assert_eq!(
        fs::read_to_string(dest.join("main.py")).expect("read main.py"),
        "print('hi')"
    );
    assert_eq!(
        fs::read_to_string(dest.join("data/config.json")).expect("read config"),
        "{}"
    );
    assert!(!dest.join("pkg").exists());

    let events = lock_mutex_recover(&sink.events, "test sink");
    assert!(!events.is_empty());
    assert!(events.first().is_some_and(|e| e.progress.is_none()));
    assert!(events.last().is_some_and(|e| e.progress.is_none()));
    assert!(events.iter().all(|e| e.kind == "deploy" && e.id == "core"));
}

#[test]
fn tar_gz_mapped_routes_and_skips_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let tar_path = temp.path().join("mapped.tar.gz");
    write_tar_gz(
        &tar_path,
        &[
            (b"core/a.txt", b"", b'0', b"keep"),
            (b"data/b.txt", b"", b'0', b"skip"),
        ],
    );
    let dest = temp.path().join("out");
    let dest_for_closure = dest.clone();

    extract_tar_gz_mapped(
        &tar_path,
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
fn tar_gz_rejects_traversal_absolute_and_drive_paths() {
    for bad_name in [
        &b"../evil.txt"[..],
        b"pkg/../../evil.txt",
        b"/abs.txt",
        b"C:/evil.txt",
        b"foo\nbar",
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let tar_path = temp.path().join("bad.tar.gz");
        write_tar_gz(&tar_path, &[(bad_name, b"", b'0', b"evil")]);
        let dest = temp.path().join("out");

        let flat_err = extract_tar_gz_flat(&tar_path, &dest, None)
            .expect_err("flat extraction should reject unsafe path");
        assert_eq!(flat_err.kind(), ErrorKind::Io);

        let mapped_err = extract_tar_gz_mapped(&tar_path, &dest, |_| None, None)
            .expect_err("mapped extraction should reject unsafe path");
        assert_eq!(mapped_err.kind(), ErrorKind::Io);
        assert!(!temp.path().join("evil.txt").exists());
    }
}

#[test]
fn tar_gz_hardlinks_resolve_relative_and_archive_root_targets() {
    let temp = tempfile::tempdir().expect("tempdir");
    let tar_path = temp.path().join("hard.tar.gz");
    write_tar_gz(
        &tar_path,
        &[
            (b"pkg/target.txt", b"", b'0', b"shared"),
            (b"pkg/rel_hard.txt", b"target.txt", b'1', b""),
            (b"pkg/root_hard.txt", b"pkg/target.txt", b'1', b""),
        ],
    );
    let dest = temp.path().join("out");

    extract_tar_gz_flat(&tar_path, &dest, None).expect("extract hardlinks");

    assert_eq!(
        fs::read_to_string(dest.join("rel_hard.txt")).expect("read rel hardlink"),
        "shared"
    );
    assert_eq!(
        fs::read_to_string(dest.join("root_hard.txt")).expect("read root hardlink"),
        "shared"
    );
}

#[test]
fn tar_gz_hardlinks_reject_missing_or_escaping_targets() {
    for target in [
        &b"missing.txt"[..],
        b"../outside.txt",
        b"../../outside.txt",
        b"/etc/passwd",
        b"C:/windows/win.ini",
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let tar_path = temp.path().join("bad_hard.tar.gz");
        write_tar_gz(
            &tar_path,
            &[
                (b"pkg/target.txt", b"", b'0', b"data"),
                (b"pkg/hard.txt", target, b'1', b""),
            ],
        );
        let dest = temp.path().join("out");
        assert!(
            extract_tar_gz_flat(&tar_path, &dest, None).is_err(),
            "hardlink target {target:?} should be rejected"
        );
    }
}

#[test]
fn tar_gz_symlinks_reject_escaping_targets() {
    for target in [
        &b"../../outside.txt"[..],
        b"/etc/passwd",
        b"C:/windows/win.ini",
        b"",
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let tar_path = temp.path().join("bad_sym.tar.gz");
        write_tar_gz(
            &tar_path,
            &[
                (b"pkg/target.txt", b"", b'0', b"data"),
                (b"pkg/sym.txt", target, b'2', b""),
            ],
        );
        let dest = temp.path().join("out");
        assert!(
            extract_tar_gz_flat(&tar_path, &dest, None).is_err(),
            "symlink target {target:?} should be rejected"
        );
    }
}

#[test]
fn tar_gz_symlinks_extract_and_overwrite() {
    let can_symlink = symlinks_supported();
    let temp = tempfile::tempdir().expect("tempdir");
    let tar_path = temp.path().join("links.tar.gz");
    let entries: &[RawTarEntry<'_>] = if can_symlink {
        &[
            (b"pkg/target.txt", b"", b'0', b"v1"),
            (b"pkg/hard.txt", b"pkg/target.txt", b'1', b""),
            (b"pkg/sub/sym.txt", b"../target.txt", b'2', b""),
        ]
    } else {
        &[
            (b"pkg/target.txt", b"", b'0', b"v1"),
            (b"pkg/hard.txt", b"pkg/target.txt", b'1', b""),
        ]
    };
    write_tar_gz(&tar_path, entries);
    let dest = temp.path().join("out");

    // First extraction.
    extract_tar_gz_flat(&tar_path, &dest, None).expect("first extract");
    assert_eq!(
        fs::read_to_string(dest.join("hard.txt")).expect("read hardlink"),
        "v1"
    );
    if can_symlink {
        assert_eq!(
            fs::read_to_string(dest.join("sub/sym.txt")).expect("read symlink"),
            "v1"
        );
    }

    // Second extraction over existing files/links must overwrite cleanly.
    let updated_entries: &[RawTarEntry<'_>] = if can_symlink {
        &[
            (b"pkg/target.txt", b"", b'0', b"v2"),
            (b"pkg/hard.txt", b"pkg/target.txt", b'1', b""),
            (b"pkg/sub/sym.txt", b"../target.txt", b'2', b""),
        ]
    } else {
        &[
            (b"pkg/target.txt", b"", b'0', b"v2"),
            (b"pkg/hard.txt", b"pkg/target.txt", b'1', b""),
        ]
    };
    write_tar_gz(&tar_path, updated_entries);
    extract_tar_gz_flat(&tar_path, &dest, None).expect("second extract over existing");
    assert_eq!(
        fs::read_to_string(dest.join("target.txt")).expect("read target"),
        "v2"
    );
    assert_eq!(
        fs::read_to_string(dest.join("hard.txt")).expect("read overwritten hardlink"),
        "v2"
    );
    if can_symlink {
        assert_eq!(
            fs::read_to_string(dest.join("sub/sym.txt")).expect("read overwritten symlink"),
            "v2"
        );
    }
}

#[test]
fn tar_gz_rejects_unsupported_entry_types() {
    let temp = tempfile::tempdir().expect("tempdir");
    let tar_path = temp.path().join("fifo.tar.gz");
    // '6' is a FIFO entry, which is not a regular file, dir, symlink, or hardlink.
    write_tar_gz(&tar_path, &[(b"pkg/pipe", b"", b'6', b"")]);
    let dest = temp.path().join("out");

    let err = extract_tar_gz_flat(&tar_path, &dest, None)
        .expect_err("unsupported entry type should fail");
    assert!(err.message().contains("unsupported tar entry type"));
}
