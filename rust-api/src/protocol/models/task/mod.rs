//! Operational Task model, separate from its A2A-only projection.
mod decode;
mod encode;
mod progress;
mod status;
use super::{Artifact, Message};
use crate::{json::Object, timestamp::Timestamp};
pub use progress::Progress;
pub use status::OperationalStatus;

/// A complete Task record matching the current Python operational model.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub context_id: Option<String>,
    pub status: OperationalStatus,
    pub artifacts: Vec<Artifact>,
    pub history: Vec<Message>,
    pub metadata: Object,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub title: Option<String>,
    pub description: Option<String>,
    pub progress: Option<Progress>,
    pub messages: Option<Vec<Message>>,
    pub worker_id: Option<String>,
    pub claimed_at: Option<Timestamp>,
    pub model_ref: Option<String>,
    pub subcall_model_ref: Option<String>,
    pub resolved_subcall_model_ref: Option<String>,
    pub resolved_subcall_source: Option<String>,
    pub resolved_subcall_warning: Option<String>,
}
