use super::{Message, ModelError, WireModel, fields::*};
use crate::json::{Object, Value};
use crate::task_state::TaskState;

/// Protocol status, distinct from the internal task's operational metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskStatusInfo {
    pub state: TaskState,
    pub message: Option<Message>,
    pub timestamp: Option<String>,
}
impl WireModel for TaskStatusInfo {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let fields = object(value, "status")?;
        let name = string(fields.get("state"), "state", None)?;
        let state = TaskState::from_internal(&name)
            .filter(|state| state.as_str() == name)
            .ok_or_else(|| error("state", "invalid protocol state"))?;
        Ok(Self {
            state,
            message: optional_model(fields.get("message"))?,
            timestamp: optional_string(fields.get("timestamp"), "timestamp")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut fields =
            Object::from([("state".into(), Value::String(self.state.as_str().into()))]);
        put(
            &mut fields,
            "message",
            self.message.as_ref().map(WireModel::to_value),
        );
        put(
            &mut fields,
            "timestamp",
            self.timestamp.clone().map(Value::String),
        );
        Value::Object(fields)
    }
}
