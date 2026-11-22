use super::{ModelError, fields};
use crate::json::{Object, Value};
/// Legacy worker release body. Diagnostics are retained but not interpreted.
/// No Debug implementation: results, errors and diagnostics may contain content.
#[derive(Clone, PartialEq)]
pub struct ReleaseRequest {
    pub task_id: String,
    pub status: String,
    pub result: Option<String>,
    pub error: Option<String>,
    pub session_id: Option<String>,
    pub diagnostics: Value,
}
impl ReleaseRequest {
    pub fn from_value(value: &Value) -> Result<Self, ModelError> {
        let object = fields::object(value, "release")?;
        Ok(Self {
            task_id: fields::string(object.get("task_id"), "task_id", None)?,
            status: fields::string(object.get("status"), "status", Some("completed"))?,
            result: fields::optional_string(object.get("result"), "result")?,
            error: fields::optional_string(object.get("error"), "error")?,
            session_id: fields::optional_string(object.get("session_id"), "session_id")?,
            diagnostics: object.get("diagnostics").cloned().unwrap_or(Value::Null),
        })
    }
    pub fn to_value(&self) -> Value {
        Value::Object(Object::from([
            ("task_id".into(), Value::String(self.task_id.clone())),
            ("status".into(), Value::String(self.status.clone())),
            ("result".into(), optional(&self.result)),
            ("error".into(), optional(&self.error)),
            ("session_id".into(), optional(&self.session_id)),
            ("diagnostics".into(), self.diagnostics.clone()),
        ]))
    }
}
fn optional(value: &Option<String>) -> Value {
    value.clone().map(Value::String).unwrap_or(Value::Null)
}
