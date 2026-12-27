use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// Identifies a managed component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComponentId {
    #[serde(rename = "python")]
    Python,
    #[serde(rename = "python_compat")]
    PythonCompat,
    #[serde(rename = "nodejs")]
    Nodejs,
    #[serde(rename = "uv")]
    UV,
}

impl ComponentId {
    /// Component identifier used by commands, snapshots, and progress events.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::PythonCompat => "python_compat",
            Self::Nodejs => "nodejs",
            Self::UV => "uv",
        }
    }

    /// Human-readable display name.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Python => "Python 3.12",
            Self::PythonCompat => "Python 3.10",
            Self::Nodejs => "Node.js (LTS)",
            Self::UV => "uv",
        }
    }

    /// Parse a string id (e.g. from the CLI) into a `ComponentId`.
    pub fn from_str_id(s: &str) -> Option<Self> {
        match s {
            "python" => Some(Self::Python),
            "python_compat" | "python-compat" => Some(Self::PythonCompat),
            "nodejs" => Some(Self::Nodejs),
            "uv" => Some(Self::UV),
            _ => None,
        }
    }
}

impl fmt::Display for ComponentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ComponentId {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self> {
        Self::from_str_id(s).ok_or_else(|| {
            AppError::other(format!(
                "Unknown component '{s}'. Expected one of: python, python_compat, nodejs, uv"
            ))
        })
    }
}

/// Status of a single component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentStatus {
    pub id: String,
    pub installed: bool,
    pub display_name: String,
    pub description: String,
}

/// Snapshot of all component statuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentsSnapshot {
    pub components: Vec<ComponentStatus>,
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::ComponentId;

    #[test]
    fn component_id_string_roundtrip() {
        for id in [
            ComponentId::Python,
            ComponentId::PythonCompat,
            ComponentId::Nodejs,
            ComponentId::UV,
        ] {
            assert_eq!(ComponentId::from_str_id(id.as_str()), Some(id));
            assert_eq!(id.to_string().parse::<ComponentId>().expect("parse"), id);
            let json = serde_json::to_string(&id).expect("serialize");
            assert_eq!(json, format!("\"{}\"", id.as_str()));
            let decoded: ComponentId = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(decoded, id);
        }
        assert_eq!(
            ComponentId::from_str_id("python-compat"),
            Some(ComponentId::PythonCompat)
        );
        assert_eq!(ComponentId::from_str_id("unknown"), None);
    }
}
