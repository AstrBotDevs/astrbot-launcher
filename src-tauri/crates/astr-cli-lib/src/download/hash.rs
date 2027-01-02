//! SHA-256 hashing and digest verification helpers.

use std::fs;
use std::io::Read as _;
use std::path::Path;

use sha2::{Digest as _, Sha256};

use crate::error::{AppError, Result};

/// Normalize a SHA-256 digest string (`"sha256:<hex>"` or bare `"<hex>"`).
pub fn normalize_sha256_digest(raw: &str) -> Option<String> {
    let hex = raw.trim();
    let hex = hex
        .strip_prefix("sha256:")
        .or_else(|| hex.strip_prefix("SHA256:"))
        .unwrap_or(hex)
        .trim();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

pub(super) fn hash_mismatch_error(path: &Path, expected: &str, actual: &str) -> AppError {
    AppError::network(format!(
        "SHA-256 mismatch for {}: expected {expected}, got {actual}",
        path.display()
    ))
    .with_payload("expected_sha256", expected)
    .with_payload("actual_sha256", actual)
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}

/// Stream a file through SHA-256.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|e| AppError::io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| AppError::io(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

/// Verify an on-disk file against an expected SHA-256 hex digest.
pub fn verify_sha256(path: &Path, expected: &str, label: &str) -> Result<()> {
    let actual = sha256_file(path)?;
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(hash_mismatch_error(path, expected, &actual)
            .with_payload("artifact", label.to_string()))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_github_sha256_digests() {
        let hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(normalize_sha256_digest(hex), Some(hex.to_string()));
        assert_eq!(
            normalize_sha256_digest(&format!("sha256:{}", hex.to_ascii_uppercase())),
            Some(hex.to_string())
        );
        assert_eq!(normalize_sha256_digest("sha256:short"), None);
        assert_eq!(normalize_sha256_digest(""), None);
    }

    #[test]
    fn sha256_verification_detects_corrupted_archive() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("archive.bin");
        fs::write(&file, b"hello world").expect("write file");
        let digest = sha256_file(&file).expect("hash file");
        assert_eq!(
            digest,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
        verify_sha256(&file, &digest, "archive").expect("matching digest");

        fs::write(&file, b"hello corrupted").expect("corrupt file");
        let err = verify_sha256(&file, &digest, "archive").expect_err("must reject corruption");
        assert_eq!(
            err.payload().get("expected_sha256").map(String::as_str),
            Some(digest.as_str())
        );
    }
}
