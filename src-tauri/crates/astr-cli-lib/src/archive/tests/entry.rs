use std::fs;

use crate::archive::extract::write_entry;
use crate::error::ErrorKind;

#[test]
fn write_entry_creates_dirs_and_checks_declared_size() {
    let temp = tempfile::tempdir().expect("tempdir");
    let out_dir = temp.path().join("a/b");
    write_entry(&out_dir, true, &mut &b""[..], None, None).expect("create dir");
    assert!(out_dir.is_dir());

    let out_file = out_dir.join("hello.txt");
    write_entry(&out_file, false, &mut &b"hello"[..], None, Some(5)).expect("write file");
    assert_eq!(fs::read(&out_file).expect("read file"), b"hello");

    let err = write_entry(&out_file, false, &mut &b"hi"[..], None, Some(5))
        .expect_err("size mismatch should fail");
    assert_eq!(err.kind(), ErrorKind::Io);
    assert!(err.message().contains("size mismatch"));
}

#[cfg(windows)]
#[test]
fn map_io_error_reports_lock_violations_with_payload() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("locked.bin");
    let err = crate::archive::extract::map_io_error(
        "failed to create file",
        &path,
        std::io::Error::from_raw_os_error(32),
    );
    assert_eq!(err.kind(), ErrorKind::ProcessLocking);
    assert_eq!(
        err.payload().get("path").map(String::as_str),
        Some(path.display().to_string().as_str())
    );
    assert_eq!(
        err.payload().get("reason").map(String::as_str),
        Some("locked")
    );
}
