//! Content extraction for the legacy worker message sync format. This is a
//! projection only: it neither authorizes the message nor persists it.
use crate::json::{self, Object, Value};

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
// Match json.dumps(..., ensure_ascii=True) string escaping and separators.
// Numeric tokens retain their input spelling rather than Python float rounding;
// byte-for-byte numeric fallback-text parity remains to be implemented.
fn python_json(value: &Value) -> String {
    match value {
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
