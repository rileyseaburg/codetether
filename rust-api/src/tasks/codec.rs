//! Legacy-compatible Redis hashes with additive fields for complete Task data.
use super::Error;
use crate::{
    json::{self, Object, Value},
    protocol::models::{Message, Task, WireModel},
    redis::Reply,
};
use std::collections::BTreeMap;
pub(super) type Hash = BTreeMap<String, String>;

pub(super) fn hash(reply: Reply) -> Result<Hash, Error> {
    let Reply::Array(Some(values)) = reply else {
        return Err(Error::InvalidRecord);
    };
    if values.len() % 2 != 0 {
        return Err(Error::InvalidRecord);
    }
    let mut fields = Hash::new();
    let mut values = values.into_iter();
    while let Some(key) = values.next() {
        fields.insert(
            text(key)?,
            text(values.next().ok_or(Error::InvalidRecord)?)?,
        );
    }
    Ok(fields)
}
pub(super) fn text(reply: Reply) -> Result<String, Error> {
    match reply {
        Reply::Bulk(Some(bytes)) | Reply::Simple(bytes) => {
            String::from_utf8(bytes).map_err(|_| Error::InvalidRecord)
        }
        _ => Err(Error::InvalidRecord),
    }
}
pub(super) fn encode(task: &Task) -> Hash {
    let Value::Object(value) = task.to_value() else {
        unreachable!()
    };
    let mut fields = Hash::new();
    for (key, value) in value.iter() {
        let name = match key.as_str() {
            "contextId" => "context_id",
            "metadata" => "task_metadata",
            name => name,
        };
        let text = match value {
            Value::String(value) => value.clone(),
            value => json::encode(value),
        };
        fields.insert(name.into(), text);
    }
    for name in [
        "title",
        "description",
        "worker_id",
        "claimed_at",
        "context_id",
        "model_ref",
        "subcall_model_ref",
        "resolved_subcall_model_ref",
        "resolved_subcall_source",
        "resolved_subcall_warning",
    ] {
        fields.entry(name.into()).or_default();
    }
    fields
        .entry("progress".into())
        .or_insert_with(|| "0.0".into());
    fields
        .entry("messages".into())
        .or_insert_with(|| "[]".into());
    fields.insert("created_at".into(), task.created_at.isoformat());
    fields.insert("updated_at".into(), task.updated_at.isoformat());
    if let Some(time) = &task.claimed_at {
        fields.insert("claimed_at".into(), time.isoformat());
    }
    fields
}
pub(super) fn decode(fields: &Hash) -> Result<Task, Error> {
    let mut value = Object::new();
    for name in ["id", "status", "created_at", "updated_at"] {
        value.insert(
            name.into(),
            Value::String(fields.get(name).ok_or(Error::InvalidRecord)?.clone()),
        );
    }
    for name in [
        "title",
        "description",
        "worker_id",
        "claimed_at",
        "context_id",
        "model_ref",
        "subcall_model_ref",
        "resolved_subcall_model_ref",
        "resolved_subcall_source",
        "resolved_subcall_warning",
    ] {
        if let Some(text) = fields.get(name).filter(|s| !s.is_empty()) {
            value.insert(name.into(), Value::String(text.clone()));
        }
    }
    value.insert(
        "progress".into(),
        Value::String(
            fields
                .get("progress")
                .cloned()
                .unwrap_or_else(|| "0.0".into()),
        ),
    );
    if let Some(Value::Array(messages)) = fields
        .get("messages")
        .and_then(|text| json::parse(text).ok())
    {
        let parsed: Result<Vec<_>, _> = messages.iter().map(Message::from_value).collect();
        if let Ok(messages) = parsed
            && !messages.is_empty()
        {
            value.insert(
                "messages".into(),
                Value::Array(messages.iter().map(WireModel::to_value).collect()),
            );
        }
    }
    for name in ["artifacts", "history", "task_metadata"] {
        if let Some(text) = fields.get(name) {
            value.insert(
                name.into(),
                json::parse(text).map_err(|_| Error::InvalidRecord)?,
            );
        }
    }
    Task::from_value(&Value::Object(value)).map_err(|_| Error::InvalidRecord)
}
