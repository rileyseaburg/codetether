//! Existing broker message storage shape.
use super::{Message, Part, WireModel};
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
impl Message {
    /// Legacy broker/model_dump payload with snake_case fields and nulls.
    pub fn stored_value(&self) -> Value {
        message(self)
    }
}
