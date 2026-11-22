use crate::json::Value;
use std::collections::BTreeMap;

pub(super) fn object<const N: usize>(fields: [(&str, Value); N]) -> BTreeMap<String, Value> {
    fields
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

pub(super) fn text(value: impl Into<String>) -> Value {
    Value::String(value.into())
}

/// Preserve Python formatter truthiness, including exact numeric zero.
pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        Value::Number(value) => value
            .as_str()
            .split(['e', 'E'])
            .next()
            .unwrap_or("")
            .bytes()
            .any(|byte| matches!(byte, b'1'..=b'9')),
    }
}
