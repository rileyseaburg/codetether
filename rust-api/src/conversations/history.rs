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
    Forbidden,
    Conflict,
    Limit,
}
/// Replace the worker snapshot after confirmed persistence. SET intentionally
/// clears prior TTL, matching worker sync. A failed/uncertain SET is not retried.
pub(super) fn replace(
    client: &Client,
    session: &SessionBinding<'_>,
    messages: &[Value],
    worker_id: &str,
    now: &crate::timestamp::Timestamp,
) -> Result<(), Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    if worker_id.is_empty() {
        return Err(Error::InvalidPayload);
    }
    if messages.len() > 4096 {
        return Err(Error::Limit);
    }
    for message in messages {
        check_message(message, session.id())?;
    }
    let payload = json::encode(&object([
        ("worker_id", Value::String(worker_id.into())),
        ("updated_at", Value::String(now.isoformat())),
        ("messages", Value::Array(messages.to_vec())),
    ]));
    if payload.len() > 1024 * 1024 {
        return Err(Error::Limit);
    }
    json::parse(&payload).map_err(|_| Error::Limit)?;
    let key = format!("a2a:agent:sessions:{}:messages", session.id());
    match client
        .command(&[b"SET", key.as_bytes(), payload.as_bytes()])
        .map_err(Error::Redis)?
    {
        Reply::Simple(value) if value == b"OK" => Ok(()),
        _ => Err(Error::InvalidPayload),
    }
}
/// Append only after the authoritative message write succeeds. This is a cache
/// update, not a database commit or a worker acknowledgement. Known compare-and-
/// set conflicts are retried; uncertain network outcomes are returned unchanged.
pub fn append(
    client: &Client,
    session: &SessionBinding<'_>,
    message: &Value,
    worker_id: Option<&str>,
    now: &crate::timestamp::Timestamp,
) -> Result<(), Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    check_message(message, session.id())?;
    let key = format!("a2a:agent:sessions:{}:messages", session.id());
    for _ in 0..8 {
        let raw = match client
            .command(&[b"GET", key.as_bytes()])
            .map_err(Error::Redis)?
        {
            Reply::Bulk(raw) => raw,
            _ => return Err(Error::InvalidPayload),
        };
        let mut payload = match raw.as_deref() {
            None => Object::new(),
            Some(bytes) => {
                match json::parse(std::str::from_utf8(bytes).map_err(|_| Error::InvalidPayload)?)
                    .map_err(|_| Error::InvalidPayload)?
                {
                    Value::Object(payload) => payload,
                    _ => return Err(Error::InvalidPayload),
                }
            }
        };
        let mut messages = match payload.remove("messages") {
            None | Some(Value::Null) => vec![],
            Some(Value::Array(messages)) => messages,
            _ => return Err(Error::InvalidPayload),
        };
        for old in &messages {
            check_message(old, session.id())?;
        }
        messages.push(message.clone());
        let worker = match payload.remove("worker_id") {
            Some(Value::String(worker)) if !worker.is_empty() => Value::String(worker),
            None | Some(Value::Null) | Some(Value::String(_)) => worker_id
                .map(|s| Value::String(s.into()))
                .unwrap_or(Value::Null),
            _ => return Err(Error::InvalidPayload),
        };
        let updated = json::encode(&object([
            ("worker_id", worker),
            ("updated_at", Value::String(now.isoformat())),
            ("messages", Value::Array(messages)),
        ]));
        // Do not write cache data that the bounded reader cannot read back.
        if updated.len() > 1024 * 1024 {
            return Err(Error::Limit);
        }
        json::parse(&updated).map_err(|_| Error::Limit)?;
        let present = if raw.is_some() {
            b"1".as_slice()
        } else {
            b"0".as_slice()
        };
        match client
            .command(&[
                b"EVAL",
                include_bytes!("append.lua"),
                b"1",
                key.as_bytes(),
                present,
                raw.as_deref().unwrap_or_default(),
                updated.as_bytes(),
            ])
            .map_err(Error::Redis)?
        {
            Reply::Integer(1) => return Ok(()),
            Reply::Integer(0) => continue,
            _ => return Err(Error::InvalidPayload),
        }
    }
    Err(Error::Conflict)
}
/// Read the existing worker cache format without altering history or its TTL.
/// None means cache miss/empty history; failures remain distinguishable so a
/// caller may report degradation while trying another authorized source.
pub fn cached(
    client: &Client,
    session: &SessionBinding<'_>,
    limit: usize,
) -> Result<Option<Value>, Error> {
    if !session.may_read() {
        return Err(Error::Forbidden);
    }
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
    if !session.may_read() {
        return Err(Error::Forbidden);
    }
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
pub(super) fn check_message(message: &Value, id: &str) -> Result<(), Error> {
    let Value::Object(message) = message else {
        return Err(Error::InvalidPayload);
    };
    for key in ["sessionID", "session_id"] {
        if let Some(value) = message.get(key)
            && value != &Value::String(id.into())
        {
            return Err(Error::WrongSession);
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
