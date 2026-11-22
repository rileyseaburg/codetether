use super::RequestId;
use crate::json::Value;
use std::collections::BTreeMap;

/// Root JSON-RPC HTTP result, preserving `server.py` response formatting.
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub body: Value,
}

fn envelope(id: &RequestId) -> BTreeMap<String, Value> {
    let mut fields = BTreeMap::from([("jsonrpc".into(), Value::String("2.0".into()))]);
    if !matches!(id.value(), Value::Null) {
        fields.insert("id".into(), id.value().clone());
    }
    fields
}

impl Response {
    /// Format success. Null result is omitted, matching the current root API.
    pub fn success(id: &RequestId, result: Value) -> Self {
        let mut fields = envelope(id);
        if !matches!(result, Value::Null) {
            fields.insert("result".into(), result);
        }
        Self {
            status: 200,
            body: Value::Object(fields),
        }
    }

    /// Format an error. The root API uses HTTP 400 except for internal errors.
    pub fn error(id: &RequestId, code: i64, message: &str) -> Self {
        let mut fields = envelope(id);
        fields.insert(
            "error".into(),
            Value::Object(BTreeMap::from([
                ("code".into(), Value::from(code)),
                ("message".into(), Value::String(message.into())),
                ("data".into(), Value::Null),
            ])),
        );
        Self {
            status: if code == -32603 { 500 } else { 400 },
            body: Value::Object(fields),
        }
    }
}
