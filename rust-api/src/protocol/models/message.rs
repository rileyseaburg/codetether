use super::{ModelError, Part, WireModel, fields::*};
use crate::json::{Object, Value};

/// Roles accepted by the A2A Message model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Agent,
}

/// A message independent of its transport, storage, or executing agent.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub message_id: String,
    pub role: Role,
    pub parts: Vec<Part>,
    pub context_id: Option<String>,
    pub task_id: Option<String>,
    pub metadata: Option<Object>,
    pub extensions: Vec<String>,
}
impl WireModel for Message {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let fields = object(value, "message")?;
        let role = match string(fields.get("role"), "role", Some("user"))?.as_str() {
            "user" => Role::User,
            "agent" => Role::Agent,
            _ => return Err(error("role", "invalid role")),
        };
        Ok(Self {
            message_id: string(
                get(fields, "message_id", "messageId"),
                "messageId",
                Some(""),
            )?,
            role,
            parts: models(fields.get("parts"), "parts")?,
            context_id: optional_string(get(fields, "context_id", "contextId"), "contextId")?,
            task_id: optional_string(get(fields, "task_id", "taskId"), "taskId")?,
            metadata: optional_object(fields.get("metadata"), "metadata")?,
            extensions: strings(fields.get("extensions"), "extensions")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut fields = Object::from([
            ("messageId".into(), Value::String(self.message_id.clone())),
            (
                "role".into(),
                Value::String(
                    match self.role {
                        Role::User => "user",
                        Role::Agent => "agent",
                    }
                    .into(),
                ),
            ),
            (
                "parts".into(),
                Value::Array(self.parts.iter().map(WireModel::to_value).collect()),
            ),
        ]);
        put(
            &mut fields,
            "contextId",
            self.context_id.clone().map(Value::String),
        );
        put(
            &mut fields,
            "taskId",
            self.task_id.clone().map(Value::String),
        );
        put(
            &mut fields,
            "metadata",
            self.metadata.clone().map(Value::Object),
        );
        fields.insert("extensions".into(), array_strings(&self.extensions));
        Value::Object(fields)
    }
}
