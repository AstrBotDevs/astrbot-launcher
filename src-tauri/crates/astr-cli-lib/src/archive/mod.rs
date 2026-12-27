//! Shared archive extraction utilities.
//!
//! Supports `.zip` and `.tar.gz` archives with path traversal, symlink, and
//! hardlink validation, plus optional flat extraction that strips a single
//! common top-level directory.

mod extract;
mod links;
mod path;
mod tar_gz;
#[cfg(test)]
#[allow(clippy::expect_used)] // Tests panic on failed setup/assertions for clear diagnostics.
mod tests;
mod zip_ops;

pub use extract::{ensure_unix_executable_bits, extract_archive};
pub use path::parse_entry_rel_path;
pub use tar_gz::{extract_tar_gz_flat, extract_tar_gz_mapped};
pub use zip_ops::{extract_zip_flat, extract_zip_mapped};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
}
