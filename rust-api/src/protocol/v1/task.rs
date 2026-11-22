use super::{
    Artifact, Message, ModelError, TaskState, WireModel, error, fields, identifier, metadata,
    models, optional_string, put_metadata, put_models,
};
use crate::{
    json::{Object, Value},
    timestamp::ProtoTimestamp,
};
#[derive(Clone, Debug, PartialEq)]
pub struct TaskStatus {
    pub state: TaskState,
    pub message: Option<Message>,
    pub timestamp: Option<ProtoTimestamp>,
}
impl WireModel for TaskStatus {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(value, "status", &["state", "message", "timestamp"], &[])?;
        let state =
            TaskState::from_value(row.get("state").ok_or_else(|| error("state", "required"))?)?;
        let message = match row.get("message") {
            None | Some(Value::Null) => None,
            Some(value) => Some(Message::from_value(value)?),
        };
        let timestamp = optional_string(&row, "timestamp")?
            .map(|s| {
                ProtoTimestamp::parse(&s)
                    .map_err(|_| error("timestamp", "invalid RFC 3339 timestamp"))
            })
            .transpose()?;
        Ok(Self {
            state,
            message,
            timestamp,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([("state".into(), self.state.to_value())]);
        if let Some(value) = &self.message {
            row.insert("message".into(), value.to_value());
        }
        if let Some(value) = &self.timestamp {
            row.insert("timestamp".into(), Value::String(value.as_str().into()));
        }
        Value::Object(row)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub context_id: Option<String>,
    pub status: TaskStatus,
    pub artifacts: Vec<Artifact>,
    pub history: Vec<Message>,
    pub metadata: Option<Object>,
}
impl WireModel for Task {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "task",
            &[
                "id",
                "contextId",
                "status",
                "artifacts",
                "history",
                "metadata",
            ],
            &[("context_id", "contextId")],
        )?;
        Ok(Self {
            id: identifier(&row, "id")?,
            context_id: optional_string(&row, "contextId")?,
            status: TaskStatus::from_value(
                row.get("status")
                    .ok_or_else(|| error("status", "required"))?,
            )?,
            artifacts: models(&row, "artifacts")?,
            history: models(&row, "history")?,
            metadata: metadata(&row)?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([
            ("id".into(), Value::String(self.id.clone())),
            ("status".into(), self.status.to_value()),
        ]);
        if let Some(id) = &self.context_id {
            row.insert("contextId".into(), Value::String(id.clone()));
        }
        put_models(&mut row, "artifacts", &self.artifacts);
        put_models(&mut row, "history", &self.history);
        put_metadata(&mut row, &self.metadata);
        Value::Object(row)
    }
}
