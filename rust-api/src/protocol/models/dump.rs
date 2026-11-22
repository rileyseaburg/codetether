//! Default Python model_dump(mode='json') shape used by task RPC results.
use super::{Artifact, Message, Part, Task, WireModel};
use crate::json::{Object, Value};
fn fields(value: Value) -> Object {
    let Value::Object(fields) = value else {
        unreachable!()
    };
    fields
}
fn rename(fields: &mut Object, old: &str, new: &str) {
    if let Some(value) = fields.remove(old) {
        fields.insert(new.into(), value);
    }
}
fn nulls(fields: &mut Object, names: &[&str]) {
    for name in names {
        if !fields.contains_key(*name) {
            fields.insert((*name).into(), Value::Null);
        }
    }
}
fn part(part: &Part) -> Value {
    let mut value = fields(part.to_value());
    nulls(&mut value, &["text", "file", "data", "metadata"]);
    if let Some(file) = &part.file {
        let mut file = fields(file.to_value());
        rename(&mut file, "mimeType", "mime_type");
        nulls(&mut file, &["bytes", "uri", "mime_type", "name"]);
        value.insert("file".into(), Value::Object(file));
    }
    Value::Object(value)
}
fn message(message: &Message) -> Value {
    let mut value = fields(message.to_value());
    for (old, new) in [
        ("messageId", "message_id"),
        ("contextId", "context_id"),
        ("taskId", "task_id"),
    ] {
        rename(&mut value, old, new);
    }
    nulls(&mut value, &["context_id", "task_id", "metadata"]);
    value.insert(
        "parts".into(),
        Value::Array(message.parts.iter().map(part).collect()),
    );
    Value::Object(value)
}
fn artifact(artifact: &Artifact) -> Value {
    let mut value = fields(artifact.to_value());
    rename(&mut value, "artifactId", "artifact_id");
    nulls(&mut value, &["name", "description"]);
    value.insert(
        "parts".into(),
        Value::Array(artifact.parts.iter().map(part).collect()),
    );
    Value::Object(value)
}
impl Task {
    /// Task payload returned by current tasks/get and tasks/cancel handlers.
    /// User data and metadata keys are opaque and are never renamed.
    pub fn rpc_value(&self) -> Value {
        let mut value = fields(self.to_value());
        rename(&mut value, "contextId", "context_id");
        rename(&mut value, "metadata", "task_metadata");
        nulls(
            &mut value,
            &[
                "context_id",
                "title",
                "description",
                "progress",
                "messages",
                "worker_id",
                "claimed_at",
                "model_ref",
                "subcall_model_ref",
                "resolved_subcall_model_ref",
                "resolved_subcall_source",
                "resolved_subcall_warning",
            ],
        );
        value.insert(
            "artifacts".into(),
            Value::Array(self.artifacts.iter().map(artifact).collect()),
        );
        value.insert(
            "history".into(),
            Value::Array(self.history.iter().map(message).collect()),
        );
        if let Some(messages) = &self.messages {
            value.insert(
                "messages".into(),
                Value::Array(messages.iter().map(message).collect()),
            );
        }
        Value::Object(value)
    }
}

impl Message {
    /// Legacy broker/model_dump payload with snake_case fields and nulls.
    pub fn stored_value(&self) -> Value {
        message(self)
    }
}
