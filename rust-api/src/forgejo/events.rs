//! Bounded transcript normalization with IDs independent of a fetched window.
use crate::json::{self, Object, Value};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    TooLarge,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub(crate) external_id: String,
    pub(crate) kind: String,
    pub(crate) payload: Object,
}

impl Event {
    pub fn external_id(&self) -> &str {
        &self.external_id
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn payload(&self) -> &Object {
        &self.payload
    }
}

/// Normalize stored messages. IDs must be durable message IDs, never list indices.
pub fn normalize(task: &str, messages: &[Object]) -> Result<Vec<Event>, Error> {
    if task.is_empty() || task.len() > 1024 {
        return Err(Error::Invalid);
    }
    if messages.len() > 1000 {
        return Err(Error::TooLarge);
    }
    let mut output = Vec::new();
    let mut budget = 0;
    let mut ids = std::collections::BTreeSet::new();
    for message in messages {
        let Some(Value::String(id)) = message.get("id") else {
            return Err(Error::Invalid);
        };
        if id.is_empty() || id.len() > 4096 || !ids.insert(id) {
            return Err(Error::Invalid);
        }
        let role = match message.get("role") {
            Some(Value::String(s)) => s.to_ascii_lowercase(),
            _ => String::new(),
        };
        let kind = match role.as_str() {
            "user" | "human" => "user.message",
            "system" => "system.message",
            "reasoning" => "agent.reasoning",
            _ => "agent.message",
        };
        if output.len() >= 10000 {
            return Err(Error::TooLarge);
        }
        let payload = redact_object(message, 0, &mut budget)?;
        output.push(event(task, id, 0, kind, payload)?);
        let tools: Vec<&Value> = match message.get("tool_calls") {
            Some(Value::Array(v)) => v.iter().collect(),
            Some(v @ Value::Object(_)) => vec![v],
            _ => vec![],
        };
        for (index, tool) in tools.into_iter().enumerate() {
            let Value::Object(_) = tool else { continue };
            if output.len() >= 10000 {
                return Err(Error::TooLarge);
            }
            let Value::Object(mut payload) = redact(tool, 0, &mut budget)? else {
                unreachable!()
            };
            let declared = payload.remove("codetether_event_type");
            let kind = match &declared {
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
                _ if ["result", "output"]
                    .iter()
                    .any(|k| payload.get(*k).is_some_and(|v| v != &Value::Null)) =>
                {
                    "tool.result"
                }
                _ => "tool.call",
            };
            output.push(event(task, id, index + 1, kind, payload.clone())?);
        }
    }
    Ok(output)
}
fn event(task: &str, id: &str, part: usize, kind: &str, payload: Object) -> Result<Event, Error> {
    if kind.len() > 128 || kind.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let identity = Value::Array(vec![
        Value::String(task.into()),
        Value::String(id.into()),
        Value::from(part as u64),
        Value::String(kind.into()),
        Value::Object(payload.clone()),
    ]);
    let digest = crate::hash::sha256(json::encode(&identity).as_bytes());
    let hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(Event {
        external_id: format!("ct-v1:{hash}"),
        kind: kind.into(),
        payload,
    })
}
fn redact(value: &Value, depth: usize, budget: &mut usize) -> Result<Value, Error> {
    *budget += 1;
    if depth > 32 || *budget > 2 * 1024 * 1024 {
        return Err(Error::TooLarge);
    }
    Ok(match value {
        Value::Object(map) => Value::Object(redact_object(map, depth, budget)?),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|v| redact(v, depth + 1, budget))
                .collect::<Result<_, _>>()?,
        ),
        Value::String(s) => {
            *budget += s.len();
            if *budget > 2 * 1024 * 1024 {
                return Err(Error::TooLarge);
            }
            value.clone()
        }
        _ => value.clone(),
    })
}

fn redact_object(map: &Object, depth: usize, budget: &mut usize) -> Result<Object, Error> {
    if depth > 32 {
        return Err(Error::TooLarge);
    }
    let mut out = Object::new();
    for (key, value) in map.iter() {
        *budget += key.len() + 1;
        if *budget > 2 * 1024 * 1024 {
            return Err(Error::TooLarge);
        }
        let name = key.to_ascii_lowercase().replace('-', "_");
        let secret = matches!(
            name.as_str(),
            "access_token"
                | "api_key"
                | "apikey"
                | "authorization"
                | "cookie"
                | "password"
                | "passwd"
                | "private_key"
                | "refresh_token"
                | "secret"
                | "token"
        );
        out.insert(
            key.clone(),
            if secret {
                Value::String("[REDACTED]".into())
            } else {
                redact(value, depth + 1, budget)?
            },
        );
    }
    Ok(out)
}
