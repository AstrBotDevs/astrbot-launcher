//! Progress reporting seam between library use cases and frontends (CLI, NDJSON, GUI).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEvent {
    /// "deploy" | "download"
    pub kind: String,
    pub id: String,
    pub step: String,
    pub message: String,
    pub progress: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

pub trait EventSink: Send + Sync {
    fn emit(&self, event: ProgressEvent);
}

#[derive(Default)]
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _event: ProgressEvent) {}
}

#[cfg(test)]
#[derive(Default)]
pub struct VecEventSink {
    pub events: std::sync::Mutex<Vec<ProgressEvent>>,
}

#[cfg(test)]
impl EventSink for VecEventSink {
    fn emit(&self, event: ProgressEvent) {
        crate::sync::lock_mutex_recover(&self.events, "VecEventSink.events").push(event);
    }
}
