use std::fs;
use std::path::{Path, PathBuf};

use crate::archive::parse_entry_rel_path;
use crate::archive::path::{
    detect_common_top_dir, resolve_within_dir, strip_common_top_dir, validate_rel_link_target,
};

use super::symlinks_supported;

#[test]
fn parse_entry_rel_path_accepts_safe_relative_paths() {
    assert_eq!(
        parse_entry_rel_path("foo/bar.txt"),
        Some(PathBuf::from("foo/bar.txt"))
    );
    assert_eq!(
        parse_entry_rel_path("./foo//bar.txt"),
        Some(PathBuf::from("foo/bar.txt"))
    );
    assert_eq!(
        parse_entry_rel_path("foo\\bar\\baz.txt"),
        Some(PathBuf::from("foo/bar/baz.txt"))
    );
}

#[test]
fn parse_entry_rel_path_rejects_unsafe_paths() {
    for raw in [
        "",
        ".",
        "./",
        "/",
        "..",
        "../escape.txt",
        "foo/../../escape.txt",
        "foo/..",
        "/absolute/path",
        "\\absolute\\path",
        "C:/windows/system32",
        "c:\\windows\\system32",
        "C:drive-relative",
        "a:b",
        "foo\0bar",
        "foo\nbar",
        "foo\x1b[31m",
    ] {
        assert!(
            parse_entry_rel_path(raw).is_none(),
            "expected {raw:?} to be rejected"
        );
    }
}

#[test]
fn detect_common_top_dir_handles_single_multiple_and_unsafe_entries() {
    assert_eq!(
        detect_common_top_dir(["pkg/", "pkg/main.py", "pkg/data/cfg.json"]),
        Some("pkg".to_string())
    );
    assert_eq!(
        detect_common_top_dir(["pkg\\main.py", "pkg\\data\\cfg.json"]),
        Some("pkg".to_string())
    );
    assert_eq!(detect_common_top_dir(["main.py", "README.md"]), None);
    assert_eq!(
        detect_common_top_dir(["pkg/main.py", "other/main.py"]),
        None
    );
    assert_eq!(detect_common_top_dir(["main.py", "pkg/other.py"]), None);
    assert_eq!(detect_common_top_dir(["pkg_only"]), None);
    assert_eq!(detect_common_top_dir(Vec::<&str>::new()), None);
    // Unsafe entries are ignored during top-dir detection; the extraction
    // pass rejects the archive when it encounters them.
    assert_eq!(
        detect_common_top_dir(["../evil/a.py", "pkg/b.py"]),
        Some("pkg".to_string())
    );
}

#[test]
fn strip_common_top_dir_strips_only_matching_prefix() {
    assert_eq!(
        strip_common_top_dir(Path::new("pkg/main.py"), Some("pkg")),
        Some(PathBuf::from("main.py"))
    );
    assert_eq!(strip_common_top_dir(Path::new("pkg"), Some("pkg")), None);
    assert_eq!(
        strip_common_top_dir(Path::new("pkg2/main.py"), Some("pkg")),
        None
    );
    assert_eq!(
        strip_common_top_dir(Path::new("pkg/main.py"), None),
        Some(PathBuf::from("pkg/main.py"))
    );
}

#[test]
fn validate_rel_link_target_rejects_empty_absolute_and_drive_targets() {
    assert!(validate_rel_link_target(Path::new("target.txt"), "symlink").is_ok());
    assert!(validate_rel_link_target(Path::new("../sibling/file"), "symlink").is_ok());

    for target in ["", "/etc/passwd", "C:/windows", "c:windows"] {
        assert!(
            validate_rel_link_target(Path::new(target), "symlink").is_err(),
            "expected link target {target:?} to be rejected"
        );
    }
}

#[test]
fn resolve_within_dir_rejects_parent_and_symlink_escape() {
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().join("base");
    let outside = temp.path().join("outside");
    fs::create_dir_all(base.join("sub")).expect("create base");
    fs::create_dir_all(&outside).expect("create outside");

    let resolved = resolve_within_dir(&base, Path::new("sub/new_file.txt")).expect("inside path");
    assert!(resolved.starts_with(base.canonicalize().expect("canonical base")));

    assert!(resolve_within_dir(&base, Path::new("../outside/file.txt")).is_err());
    assert!(resolve_within_dir(&base, &outside.join("file.txt")).is_err());

    if symlinks_supported() {
        let link = base.join("escape_link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).expect("create dir symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, &link).expect("create dir symlink");
        assert!(resolve_within_dir(&base, Path::new("escape_link/file.txt")).is_err());
    }
}
