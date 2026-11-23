//! A2A 1.0 wire models, kept distinct from the legacy Python-compatible models.
//! The PostgreSQL runtime wires task operations, new asynchronous/streaming
//! text submissions, context-only follow-ups, and task subscriptions.
//! Messages targeting an existing task still require further integration.
mod card;
mod message;
pub use card::AgentCard;
#[cfg(test)]
mod card_tests;
mod part;
pub use super::models::{ModelError, WireModel};
use crate::json::{Object, Value};
pub use message::{Message, Role};
pub use part::{Content, Part};
pub const VERSION: &str = "1.0";
fn fields(
    value: &Value,
    name: &'static str,
    allowed: &[&str],
    aliases: &[(&str, &str)],
) -> Result<Object, ModelError> {
    let mut row = object(value, name)?.clone();
    for (alias, canonical) in aliases {
        if let Some(value) = row.remove(alias) {
            if row.contains_key(*canonical) {
                return Err(error(name, "duplicate field alias"));
            }
            row.insert((*canonical).into(), value);
        }
    }
    if row.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(error(name, "unknown field"));
    }
    Ok(row)
}
fn error(field: &'static str, reason: &'static str) -> ModelError {
    ModelError { field, reason }
}
fn object<'a>(value: &'a Value, field: &'static str) -> Result<&'a Object, ModelError> {
    match value {
        Value::Object(row) => Ok(row),
        _ => Err(error(field, "expected object")),
    }
}
fn optional_string(row: &Object, field: &'static str) -> Result<Option<String>, ModelError> {
    match row.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(error(field, "expected string")),
    }
}
fn metadata(row: &Object) -> Result<Option<Object>, ModelError> {
    match row.get("metadata") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => object(value, "metadata").cloned().map(Some),
    }
}
fn strings(row: &Object, field: &'static str) -> Result<Vec<String>, ModelError> {
    match row.get(field) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.clone()),
                _ => Err(error(field, "expected string array")),
            })
            .collect(),
        _ => Err(error(field, "expected array")),
    }
}
mod artifact;
mod state;
#[cfg(test)]
mod tests;
pub use artifact::Artifact;
pub use state::TaskState;
fn identifier(row: &Object, key: &'static str) -> Result<String, ModelError> {
    optional_string(row, key)?
        .filter(|id| !id.is_empty())
        .ok_or_else(|| error(key, "nonempty identifier required"))
}
fn models<T: WireModel>(row: &Object, key: &'static str) -> Result<Vec<T>, ModelError> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(values)) => values.iter().map(T::from_value).collect(),
        _ => Err(error(key, "expected array")),
    }
}
fn put_models<T: WireModel>(row: &mut Object, key: &str, values: &[T]) {
    if !values.is_empty() {
        row.insert(
            key.into(),
            Value::Array(values.iter().map(WireModel::to_value).collect()),
        );
    }
}
fn put_metadata(row: &mut Object, metadata: &Option<Object>) {
    if let Some(value) = metadata {
        row.insert("metadata".into(), Value::Object(value.clone()));
    }
}
mod task;
pub use task::{Task, TaskStatus};
mod stream;
pub use stream::{ArtifactUpdate, StatusUpdate, StreamResponse};
mod integer;
mod request;
pub use request::{
    Authentication, CancelTaskRequest, GetTaskRequest, PushConfiguration, SendConfiguration,
    SendMessageRequest,
};
pub mod access;
pub mod dispatch;
#[cfg(test)]
mod dispatch_tests;
mod list;
mod stored;
pub mod stored_services;
pub mod version;
pub use list::{ListTasksRequest, ListTasksResponse};
pub mod http_dispatch;
mod list_page;
pub(crate) mod rpc_call;
pub mod stream_access;
pub mod subscription;

pub mod execution_services;

pub mod submission;

pub mod polling_subscription;

pub mod discovery;
