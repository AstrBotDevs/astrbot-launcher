use serde::Serialize;

/// Identifies a managed component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentId {
    Python,
    PythonCompat,
    Nodejs,
    UV,
}

impl ComponentId {
    /// Component identifier used by commands, snapshots, and progress events.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::PythonCompat => "python_compat",
            Self::Nodejs => "nodejs",
            Self::UV => "uv",
        }
    }

    /// Human-readable display name.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Python => "Python 3.12",
            Self::PythonCompat => "Python 3.10",
            Self::Nodejs => "Node.js (LTS)",
            Self::UV => "uv",
        }
    }

    /// Parse a string id (e.g. from the frontend) into a `ComponentId`.
    pub fn from_str_id(s: &str) -> Option<Self> {
        match s {
            "python" => Some(Self::Python),
            "python_compat" => Some(Self::PythonCompat),
            "nodejs" => Some(Self::Nodejs),
            "uv" => Some(Self::UV),
            _ => None,
        }
    }
}

/// Status of a single component, sent to the frontend.
#[derive(Debug, Clone, Serialize)]
pub struct ComponentStatus {
    pub id: String,
    pub installed: bool,
    pub display_name: String,
    pub description: String,
}

/// Snapshot of all component statuses.
#[derive(Debug, Clone, Serialize)]
pub struct ComponentsSnapshot {
    pub components: Vec<ComponentStatus>,
}
