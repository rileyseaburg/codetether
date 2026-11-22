//! History projections require a verified session/workspace binding.
use super::access::SessionBinding;
use crate::{
    json::{self, Object, Value},
    redis::{self, Client, Reply},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Redis(redis::Error),
    InvalidPayload,
    WrongSession,
}
/// Read the existing worker cache format without altering history or its TTL.
/// None means cache miss/empty history; failures remain distinguishable so a
/// caller may report degradation while trying another authorized source.
pub fn cached(
    client: &Client,
    session: &SessionBinding<'_>,
    limit: usize,
) -> Result<Option<Value>, Error> {
    let key = format!("a2a:agent:sessions:{}:messages", session.id());
    let raw = match client
        .command(&[b"GET", key.as_bytes()])
        .map_err(Error::Redis)?
    {
        Reply::Bulk(None) => return Ok(None),
        Reply::Bulk(Some(raw)) => raw,
        _ => return Err(Error::InvalidPayload),
    };
    let value = json::parse(std::str::from_utf8(&raw).map_err(|_| Error::InvalidPayload)?)
        .map_err(|_| Error::InvalidPayload)?;
    let Value::Object(payload) = value else {
        return Err(Error::InvalidPayload);
    };
    let messages = match payload.get("messages") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(messages)) => messages,
        _ => return Err(Error::InvalidPayload),
    };
    if messages.is_empty() {
        return Ok(None);
    }
    for message in messages {
        check_message(message, session.id())?;
    }
    let mut response = response(
        session.id(),
        messages.iter().take(limit).cloned().collect(),
        "worker_sync",
    );
    response.insert(
        "synced_at".into(),
        payload.get("updated_at").cloned().unwrap_or(Value::Null),
    );
    Ok(Some(Value::Object(response)))
}
/// Project canonical database rows into the legacy UI SessionMessage shape.
/// Rows must retain session_id from storage so accidental mixed-session reads
/// cannot be disguised by stamping the requested ID onto every response item.
pub fn database(session: &SessionBinding<'_>, rows: &[Object]) -> Result<Option<Value>, Error> {
    if rows.is_empty() {
        return Ok(None);
    }
    let mut messages = Vec::with_capacity(rows.len());
    for row in rows {
        if row.get("session_id") != Some(&Value::String(session.id().into())) {
            return Err(Error::WrongSession);
        }
        let field = |key: &str| row.get(key).cloned().unwrap_or(Value::Null);
        messages.push(object([
            ("id", field("id")),
            ("sessionID", Value::String(session.id().into())),
            ("role", field("role")),
            (
                "info",
                object([
                    ("role", field("role")),
                    ("model", field("model")),
                    ("content", field("content")),
                ]),
            ),
            ("time", object([("created", field("created_at"))])),
            ("model", field("model")),
            ("cost", field("cost")),
            (
                "tokens",
                row.get("tokens")
                    .cloned()
                    .unwrap_or(Value::Object(Object::new())),
            ),
        ]));
    }
    Ok(Some(Value::Object(response(
        session.id(),
        messages,
        "database",
    ))))
}
fn response(id: &str, messages: Vec<Value>, source: &str) -> Object {
    Object::from([
        ("messages".into(), Value::Array(messages)),
        ("session_id".into(), Value::String(id.into())),
        ("source".into(), Value::String(source.into())),
    ])
}
fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn check_message(message: &Value, id: &str) -> Result<(), Error> {
    let Value::Object(message) = message else {
        return Err(Error::InvalidPayload);
    };
    for key in ["sessionID", "session_id"] {
        if let Some(value) = message.get(key) {
            if value != &Value::String(id.into()) {
                return Err(Error::WrongSession);
            }
        }
    }
    if let Some(info) = message.get("info").filter(|v| **v != Value::Null) {
        check_message(info, id)?;
    }
    if let Some(parts) = message.get("parts").filter(|v| **v != Value::Null) {
        let Value::Array(parts) = parts else {
            return Err(Error::InvalidPayload);
        };
        for part in parts {
            check_message(part, id)?;
        }
    }
    Ok(())
}
