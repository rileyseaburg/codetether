//! Typed wire models matching the Python A2A model serializers.
mod artifact;
mod card;
mod dump;
mod fields;
mod legacy;
mod legacy_printable;
mod message;
mod part;
mod release;
mod status;
mod task;
use crate::json::Value;
pub use artifact::Artifact;
pub use card::AgentCard;
pub(crate) use legacy::text as python_text;
pub use message::{Message, Role};
pub use part::{FileContent, Part};
pub use release::ReleaseRequest;
pub use status::TaskStatusInfo;
pub use task::{OperationalStatus, Progress, Task};

/// A validation failure that never includes user content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelError {
    pub field: &'static str,
    pub reason: &'static str,
}

/// Decode accepted API input and emit camelCase output excluding optional nulls.
pub trait WireModel: Sized {
    fn from_value(value: &Value) -> Result<Self, ModelError>;
    fn to_value(&self) -> Value;
}
