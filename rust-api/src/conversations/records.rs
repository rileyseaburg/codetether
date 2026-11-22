//! Canonical conversation records decoded from database row values. Database
//! adapters supply timestamps as ISO strings; these codecs do not query storage.
use super::access::SessionResource;
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MissingField,
    InvalidIdentifier,
    InvalidJson,
    InvalidTimestamp,
}
pub struct SessionRecord {
    fields: Object,
    tenant_id: Option<String>,
}
impl SessionRecord {
    pub fn from_row(row: &Object) -> Result<Self, Error> {
        let id = identifier(required(row, "id")?)?;
        let workspace = row
            .get("workspace_id")
            .filter(|v| truthy(v))
            .or_else(|| row.get("codebase_id"));
        let workspace = optional_identifier(workspace)?;
        let tenant_id = optional_identifier(row.get("tenant_id"))?;
        let mut fields = Object::from([
            ("id".into(), Value::String(id)),
            (
                "workspace_id".into(),
                workspace.map(Value::String).unwrap_or(Value::Null),
            ),
            (
                "summary".into(),
                embedded(required(row, "summary")?, Value::Object(Object::new()))?,
            ),
        ]);
        for key in ["project_id", "directory", "title", "version"] {
            fields.insert(key.into(), required(row, key)?.clone());
        }
        for key in ["created_at", "updated_at"] {
            fields.insert(key.into(), timestamp(required(row, key)?)?);
        }
        fields.insert(
            "last_activity_at".into(),
            timestamp(row.get("last_activity_at").unwrap_or(&Value::Null))?,
        );
        fields.insert(
            "knative_service_name".into(),
            row.get("knative_service_name")
                .cloned()
                .unwrap_or(Value::Null),
        );
        fields.insert(
            "worker_status".into(),
            row.get("worker_status")
                .cloned()
                .unwrap_or(Value::String("pending".into())),
        );
        Ok(Self { fields, tenant_id })
    }
    /// Preserves the legacy public shape without dropping stored ownership.
    pub fn to_value(&self) -> Value {
        Value::Object(self.fields.clone())
    }
    pub fn resource(&self) -> Result<SessionResource, Error> {
        Ok(SessionResource {
            id: identifier(&self.fields["id"])?,
            workspace_id: identifier(&self.fields["workspace_id"])?,
            tenant_id: self.tenant_id.clone(),
        })
    }
}
pub struct MessageRecord {
    fields: Object,
}
impl MessageRecord {
    pub fn from_row(row: &Object) -> Result<Self, Error> {
        let mut fields = Object::new();
        for key in ["id", "session_id"] {
            fields.insert(key.into(), Value::String(identifier(required(row, key)?)?));
        }
        for key in ["role", "content", "model", "cost"] {
            fields.insert(key.into(), required(row, key)?.clone());
        }
        fields.insert(
            "tokens".into(),
            embedded(required(row, "tokens")?, Value::Object(Object::new()))?,
        );
        fields.insert(
            "tool_calls".into(),
            embedded(required(row, "tool_calls")?, Value::Array(vec![]))?,
        );
        fields.insert(
            "created_at".into(),
            timestamp(required(row, "created_at")?)?,
        );
        Ok(Self { fields })
    }
    pub fn fields(&self) -> &Object {
        &self.fields
    }
    pub fn to_value(&self) -> Value {
        Value::Object(self.fields.clone())
    }
}
fn required<'a>(row: &'a Object, key: &str) -> Result<&'a Value, Error> {
    row.get(key).ok_or(Error::MissingField)
}
fn identifier(value: &Value) -> Result<String, Error> {
    match value {
        Value::String(s) if !s.is_empty() => Ok(s.clone()),
        _ => Err(Error::InvalidIdentifier),
    }
}
fn optional_identifier(value: Option<&Value>) -> Result<Option<String>, Error> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => identifier(value).map(Some),
    }
}
fn embedded(value: &Value, default: Value) -> Result<Value, Error> {
    match value {
        Value::Null => Ok(default),
        Value::String(s) => json::parse(s).map_err(|_| Error::InvalidJson),
        value => Ok(value.clone()),
    }
}
fn timestamp(value: &Value) -> Result<Value, Error> {
    if *value == Value::Null {
        return Ok(Value::Null);
    }
    if !matches!(value, Value::String(_)) {
        return Err(Error::InvalidTimestamp);
    }
    Timestamp::from_value(value)
        .map(|t| Value::String(t.isoformat()))
        .map_err(|_| Error::InvalidTimestamp)
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_str().parse::<f64>() != Ok(0.0),
    }
}
