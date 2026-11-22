use super::{
    Artifact, Message, ModelError, Task, TaskStatus, WireModel, error, fields, identifier,
    metadata, put_metadata,
};
use crate::json::{Object, Value};
#[derive(Clone, Debug, PartialEq)]
pub enum StreamResponse {
    Task(Task),
    Message(Message),
    StatusUpdate(StatusUpdate),
    ArtifactUpdate(ArtifactUpdate),
}
impl WireModel for StreamResponse {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "stream",
            &["task", "message", "statusUpdate", "artifactUpdate"],
            &[
                ("status_update", "statusUpdate"),
                ("artifact_update", "artifactUpdate"),
            ],
        )?;
        let present: Vec<_> = row.iter().filter(|(_, v)| **v != Value::Null).collect();
        let [(key, value)] = present.as_slice() else {
            return Err(error("stream", "exactly one event required"));
        };
        match key.as_str() {
            "task" => Task::from_value(value).map(Self::Task),
            "message" => Message::from_value(value).map(Self::Message),
            "statusUpdate" => StatusUpdate::from_value(value).map(Self::StatusUpdate),
            "artifactUpdate" => ArtifactUpdate::from_value(value).map(Self::ArtifactUpdate),
            _ => Err(error("stream", "unknown event")),
        }
    }
    fn to_value(&self) -> Value {
        let (key, value) = match self {
            Self::Task(value) => ("task", value.to_value()),
            Self::Message(value) => ("message", value.to_value()),
            Self::StatusUpdate(value) => ("statusUpdate", value.to_value()),
            Self::ArtifactUpdate(value) => ("artifactUpdate", value.to_value()),
        };
        Value::Object(Object::from([(key.into(), value)]))
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct StatusUpdate {
    pub task_id: String,
    pub context_id: String,
    pub status: TaskStatus,
    pub metadata: Option<Object>,
}
impl WireModel for StatusUpdate {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "statusUpdate",
            &["taskId", "contextId", "status", "metadata"],
            &[("task_id", "taskId"), ("context_id", "contextId")],
        )?;
        Ok(Self {
            task_id: identifier(&row, "taskId")?,
            context_id: identifier(&row, "contextId")?,
            status: TaskStatus::from_value(
                row.get("status")
                    .ok_or_else(|| error("status", "required"))?,
            )?,
            metadata: metadata(&row)?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([
            ("taskId".into(), Value::String(self.task_id.clone())),
            ("contextId".into(), Value::String(self.context_id.clone())),
            ("status".into(), self.status.to_value()),
        ]);
        put_metadata(&mut row, &self.metadata);
        Value::Object(row)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct ArtifactUpdate {
    pub task_id: String,
    pub context_id: String,
    pub artifact: Artifact,
    pub append: bool,
    pub last_chunk: bool,
    pub metadata: Option<Object>,
}
impl WireModel for ArtifactUpdate {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "artifactUpdate",
            &[
                "taskId",
                "contextId",
                "artifact",
                "append",
                "lastChunk",
                "metadata",
            ],
            &[
                ("task_id", "taskId"),
                ("context_id", "contextId"),
                ("last_chunk", "lastChunk"),
            ],
        )?;
        let boolean = |key| match row.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(value)) => Ok(*value),
            _ => Err(error(key, "expected boolean")),
        };
        Ok(Self {
            task_id: identifier(&row, "taskId")?,
            context_id: identifier(&row, "contextId")?,
            artifact: Artifact::from_value(
                row.get("artifact")
                    .ok_or_else(|| error("artifact", "required"))?,
            )?,
            append: boolean("append")?,
            last_chunk: boolean("lastChunk")?,
            metadata: metadata(&row)?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([
            ("taskId".into(), Value::String(self.task_id.clone())),
            ("contextId".into(), Value::String(self.context_id.clone())),
            ("artifact".into(), self.artifact.to_value()),
        ]);
        if self.append {
            row.insert("append".into(), Value::Bool(true));
        }
        if self.last_chunk {
            row.insert("lastChunk".into(), Value::Bool(true));
        }
        put_metadata(&mut row, &self.metadata);
        Value::Object(row)
    }
}
