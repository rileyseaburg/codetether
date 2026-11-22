//! Convert existing durable records to current wire models without rewriting
//! storage or exposing internal worker/routing fields. Invalid content fails.
use super::{
    Artifact, Message, ModelError, Part, Role, Task, TaskState, TaskStatus, WireModel, error,
};
use crate::{
    json::{Object, Value},
    protocol::models as stored,
    task_state,
    timestamp::ProtoTimestamp,
};
impl TryFrom<&stored::Task> for Task {
    type Error = ModelError;
    fn try_from(record: &stored::Task) -> Result<Self, Self::Error> {
        if record.id.is_empty() {
            return Err(error("id", "stored task has no identity"));
        }
        let state = match record.status.canonical() {
            task_state::TaskState::Submitted => TaskState::Submitted,
            task_state::TaskState::Working => TaskState::Working,
            task_state::TaskState::Completed => TaskState::Completed,
            task_state::TaskState::Failed => TaskState::Failed,
            task_state::TaskState::Cancelled => TaskState::Canceled,
            task_state::TaskState::InputRequired => TaskState::InputRequired,
            task_state::TaskState::Rejected => TaskState::Rejected,
            task_state::TaskState::AuthRequired => TaskState::AuthRequired,
        };
        Ok(Self {
            id: record.id.clone(),
            context_id: record.context_id.clone(),
            status: TaskStatus {
                state,
                message: None,
                timestamp: Some(
                    ProtoTimestamp::from_stored(&record.updated_at)
                        .map_err(|_| error("timestamp", "invalid stored timestamp"))?,
                ),
            },
            artifacts: record
                .artifacts
                .iter()
                .map(Artifact::try_from)
                .collect::<Result<_, _>>()?,
            history: record
                .history
                .iter()
                .map(Message::try_from)
                .collect::<Result<_, _>>()?,
            metadata: Some(record.metadata.clone()),
        })
    }
}
impl TryFrom<&stored::Message> for Message {
    type Error = ModelError;
    fn try_from(record: &stored::Message) -> Result<Self, Self::Error> {
        if record.message_id.is_empty() {
            return Err(error("messageId", "stored message has no identity"));
        }
        Ok(Self {
            message_id: record.message_id.clone(),
            role: match record.role {
                stored::Role::User => Role::User,
                stored::Role::Agent => Role::Agent,
            },
            parts: record
                .parts
                .iter()
                .map(Part::try_from)
                .collect::<Result<_, _>>()?,
            context_id: record.context_id.clone(),
            task_id: record.task_id.clone(),
            metadata: record.metadata.clone(),
            extensions: record.extensions.clone(),
            reference_task_ids: vec![],
        })
    }
}
impl TryFrom<&stored::Artifact> for Artifact {
    type Error = ModelError;
    fn try_from(record: &stored::Artifact) -> Result<Self, Self::Error> {
        if record.artifact_id.is_empty() || record.parts.is_empty() {
            return Err(error(
                "artifact",
                "stored artifact lacks identity or content",
            ));
        }
        Ok(Self {
            artifact_id: record.artifact_id.clone(),
            name: record.name.clone(),
            description: record.description.clone(),
            parts: record
                .parts
                .iter()
                .map(Part::try_from)
                .collect::<Result<_, _>>()?,
            metadata: Some(record.metadata.clone()),
            extensions: record.extensions.clone(),
        })
    }
}
impl TryFrom<&stored::Part> for Part {
    type Error = ModelError;
    fn try_from(record: &stored::Part) -> Result<Self, Self::Error> {
        let mut row = Object::new();
        if let Some(value) = &record.text {
            row.insert("text".into(), Value::String(value.clone()));
        }
        if let Some(value) = &record.data {
            row.insert("data".into(), value.clone());
        }
        if let Some(file) = &record.file {
            if let Some(value) = &file.bytes {
                row.insert("raw".into(), Value::String(value.clone()));
            }
            if let Some(value) = &file.uri {
                row.insert("url".into(), Value::String(value.clone()));
            }
            if let Some(value) = &file.name {
                row.insert("filename".into(), Value::String(value.clone()));
            }
            if let Some(value) = &file.mime_type {
                row.insert("mediaType".into(), Value::String(value.clone()));
            }
        }
        let expected = match record.kind.as_str() {
            "text" => record.text.is_some(),
            "data" => record.data.is_some(),
            "file" => record.file.is_some(),
            _ => false,
        };
        if !expected {
            return Err(error("part", "stored kind and content disagree"));
        }
        if let Some(value) = &record.metadata {
            row.insert("metadata".into(), Value::Object(value.clone()));
        }
        Self::from_value(&Value::Object(row))
    }
}
