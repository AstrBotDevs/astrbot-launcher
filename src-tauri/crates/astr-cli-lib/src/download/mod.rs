//! Downloading, hashing, and caching of AstrBot version archives and runtime assets.

mod hash;
mod http;
mod version;

pub use hash::{normalize_sha256_digest, sha256_file, verify_sha256};
pub use http::{
    DownloadOptions, download_file_verified, download_file_with_fallbacks, emit_download_progress,
};
pub use version::{
    CleanupWarning, download_version, ensure_version_archive, redownload_version_archive,
    remove_version, version_users,
};
