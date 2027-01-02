use serde::{Deserialize, Serialize};

/// Metadata stored as `backup.toml` at the root of every backup archive.
///
/// Fields that older archives may still carry (`includes_venv`,
/// `includes_data`, `arch_target`, `format_version`) are simply ignored on
/// read — no production behavior ever consumed them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupMetadata {
    pub created_at: String,
    pub instance_name: String,
    pub instance_id: String,
    pub version: String,
    #[serde(default)]
    pub auto_generated: bool,
}

/// One entry in `astr backup list`.
#[derive(Debug, Clone, Serialize)]
pub struct BackupInfo {
    pub filename: String,
    pub path: String,
    pub metadata: BackupMetadata,
    pub corrupted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
}
