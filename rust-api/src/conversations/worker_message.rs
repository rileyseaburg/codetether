//! Legacy worker message field projection and preparation of authorized writes.
//! This module does not authenticate workers or execute database writes.
use super::{access::SessionBinding, history, message_write};
pub struct Usage {
    pub provider: String,
    pub model: String,
    pub counts: crate::billing::TokenCounts,
}
/// Select the usage submitted by the Python sync handler. Tenant, session and
/// message IDs must be bound independently before recording or charging usage.
pub fn usage(message: &Object) -> Result<Option<Usage>, crate::billing::InvalidCount> {
    let normalized = record(message, "");
    if normalized.get("role") != Some(&Value::String("assistant".into())) {
        return Ok(None);
    }
    let Some(Value::String(model)) = normalized.get("model") else {
        return Ok(None);
    };
    let Some(Value::Object(tokens)) = message.get("tokens") else {
        return Ok(None);
    };
    let counts = crate::billing::TokenCounts::from_object(tokens)?;
    if !counts.recordable() {
        return Ok(None);
    }
    let (provider, model) = model.split_once('/').unwrap_or(("unknown", model));
    Ok(Some(Usage {
        provider: provider.into(),
        model: model.into(),
        counts,
    }))
}
use crate::json::{self, Object, Value};
use crate::{protocol::models::python_text, timestamp::Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    InvalidMessage,
    Write(message_write::Error),
}

/// Checks the session identifiers carried by worker data before replacing them
/// with the authoritative binding. The caller must also verify worker ownership.
pub fn prepare(
    session: &SessionBinding<'_>,
    message: &Value,
    now: &Timestamp,
) -> Result<message_write::Write, Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    history::check_message(message, session.id()).map_err(|_| Error::InvalidMessage)?;
    let Value::Object(message) = message else {
        return Err(Error::InvalidMessage);
    };
    message_write::prepare(session, &record(message, session.id()), now).map_err(Error::Write)
}

/// Pure legacy field projection; not an authorization decision.
pub fn record(message: &Object, session_id: &str) -> Object {
    let info = match message.get("info") {
        Some(Value::Object(info)) => Some(info),
        _ => None,
    };
    let role = |v: Option<&Value>| match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let role = role(message.get("role")).or_else(|| role(info.and_then(|i| i.get("role"))));
    let model = model(message.get("model")).or_else(|| model(info.and_then(|i| i.get("model"))));
    let created = timestamp(message.get("created_at")).or_else(|| match message.get("time") {
        Some(Value::Object(t)) => timestamp(t.get("created")),
        _ => None,
    });
    let text = |s: Option<String>| s.map(Value::String).unwrap_or(Value::Null);
    Object::from([
        (
            "id".into(),
            message.get("id").cloned().unwrap_or(Value::Null),
        ),
        ("session_id".into(), Value::String(session_id.into())),
        ("role".into(), text(role)),
        ("content".into(), text(content(message))),
        ("model".into(), text(model)),
        ("created_at".into(), text(created)),
        (
            "cost".into(),
            message.get("cost").cloned().unwrap_or(Value::Null),
        ),
        (
            "tokens".into(),
            message
                .get("tokens")
                .cloned()
                .unwrap_or(Value::Object(Object::new())),
        ),
        (
            "tool_calls".into(),
            message
                .get("tool_calls")
                .cloned()
                .unwrap_or(Value::Array(vec![])),
        ),
    ])
}
pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_str().parse::<f64>() != Ok(0.0),
    }
}
fn model(value: Option<&Value>) -> Option<String> {
    if let Some(s) = nonblank(value) {
        return Some(s.into());
    }
    let Some(Value::Object(m)) = value else {
        return None;
    };
    let provider = m.get("providerID").filter(|v| truthy(v))?;
    let model = m.get("modelID").filter(|v| truthy(v))?;
    Some(format!("{}/{}", python_text(provider), python_text(model)))
}
pub(super) fn timestamp(value: Option<&Value>) -> Option<String> {
    let seconds = match value? {
        Value::String(s) => {
            return nonblank(value).map(|_| {
                s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
                    .into()
            });
        }
        Value::Number(n) => n.as_str().parse::<f64>().ok()?,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => return None,
    };
    Timestamp::from_epoch_seconds(if seconds > 1e11 {
        seconds / 1000.0
    } else {
        seconds
    })
    .ok()
    .map(|t| t.isoformat())
}

pub fn content(message: &Object) -> Option<String> {
    if let Some(value) = nonblank(message.get("content")) {
        return Some(value.into());
    }
    if let Some(Value::Array(parts)) = message.get("parts") {
        let texts: Vec<&str> = parts
            .iter()
            .filter_map(|part| {
                let Value::Object(part) = part else {
                    return None;
                };
                match part.get("text") {
                    Some(Value::String(text)) if !text.is_empty() => Some(text.as_str()),
                    _ => None,
                }
            })
            .collect();
        if !texts.is_empty() {
            return Some(texts.concat());
        }
    }
    let Some(Value::Object(info)) = message.get("info") else {
        return None;
    };
    if let Some(value) = nonblank(info.get("content")) {
        return Some(value.into());
    }
    let value = info.get("content")?;
    if registry(value) {
        return None;
    }
    match value {
        Value::Object(_) | Value::Array(_) => Some(python_json(value)),
        _ => None,
    }
}

fn nonblank(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(text))
            if text
                .chars()
                .any(|c| !c.is_whitespace() && !matches!(c, '\u{1c}'..='\u{1f}')) =>
        {
            Some(text)
        }
        _ => None,
    }
}
fn registry(value: &Value) -> bool {
    match value {
        Value::Object(o) => ["worker_id", "models", "registered_at"].iter().all(|k| o.contains_key(*k))
            || ["models", "global_workspace_id", "last_seen"].iter().all(|k| o.contains_key(*k)),
        Value::Array(a) if !a.is_empty() && a.iter().all(|v| matches!(v, Value::Object(_))) =>
            a.iter().take(3).all(|v| matches!(v, Value::Object(o) if o.contains_key("provider_id") && o.contains_key("capabilities"))),
        _ => false,
    }
}
// Match json.dumps(..., ensure_ascii=True) escaping, separators and numeric
// normalization rather than preserving noncanonical input number spellings.
fn python_json(value: &Value) -> String {
    match value {
        Value::Number(_) => match python_text(value).as_str() {
            "inf" => "Infinity".into(),
            "-inf" => "-Infinity".into(),
            text => text.into(),
        },
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    python_json(&Value::String(k.clone())),
                    python_json(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(python_json).collect::<Vec<_>>().join(", ")
        ),
        Value::String(_) => {
            let mut out = String::new();
            for ch in json::encode(value).chars() {
                if ch.is_ascii() && ch != '\u{7f}' {
                    out.push(ch);
                } else {
                    for unit in ch.encode_utf16(&mut [0; 2]) {
                        out.push_str(&format!("\\u{unit:04x}"));
                    }
                }
            }
            out
        }
        _ => json::encode(value),
    }
}
