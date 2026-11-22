use super::{ModelError, Part, WireModel, error, fields, metadata, optional_string, strings};
use crate::json::{Object, Value};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Agent,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub message_id: String,
    pub role: Role,
    pub parts: Vec<Part>,
    pub context_id: Option<String>,
    pub task_id: Option<String>,
    pub metadata: Option<Object>,
    pub extensions: Vec<String>,
    pub reference_task_ids: Vec<String>,
}
impl WireModel for Message {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let normalized = fields(
            value,
            "message",
            &[
                "messageId",
                "role",
                "parts",
                "contextId",
                "taskId",
                "metadata",
                "extensions",
                "referenceTaskIds",
            ],
            &[
                ("message_id", "messageId"),
                ("context_id", "contextId"),
                ("task_id", "taskId"),
                ("reference_task_ids", "referenceTaskIds"),
            ],
        )?;
        let row = &normalized;
        let message_id = optional_string(row, "messageId")?
            .filter(|id| !id.is_empty())
            .ok_or_else(|| error("messageId", "nonempty identifier required"))?;
        let role = match row.get("role") {
            Some(Value::String(s)) if s == "ROLE_USER" => Role::User,
            Some(Value::String(s)) if s == "ROLE_AGENT" => Role::Agent,
            Some(Value::Number(n)) if n.as_str() == "1" => Role::User,
            Some(Value::Number(n)) if n.as_str() == "2" => Role::Agent,
            _ => return Err(error("role", "user or agent role required")),
        };
        let Some(Value::Array(parts)) = row.get("parts") else {
            return Err(error("parts", "array required"));
        };
        Ok(Self {
            message_id,
            role,
            parts: parts
                .iter()
                .map(Part::from_value)
                .collect::<Result<_, _>>()?,
            context_id: optional_string(row, "contextId")?,
            task_id: optional_string(row, "taskId")?,
            metadata: metadata(row)?,
            extensions: strings(row, "extensions")?,
            reference_task_ids: strings(row, "referenceTaskIds")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([
            ("messageId".into(), Value::String(self.message_id.clone())),
            (
                "role".into(),
                Value::String(
                    match self.role {
                        Role::User => "ROLE_USER",
                        Role::Agent => "ROLE_AGENT",
                    }
                    .into(),
                ),
            ),
            (
                "parts".into(),
                Value::Array(self.parts.iter().map(WireModel::to_value).collect()),
            ),
        ]);
        for (key, value) in [("contextId", &self.context_id), ("taskId", &self.task_id)] {
            if let Some(value) = value {
                row.insert(key.into(), Value::String(value.clone()));
            }
        }
        if let Some(value) = &self.metadata {
            row.insert("metadata".into(), Value::Object(value.clone()));
        }
        for (key, values) in [
            ("extensions", &self.extensions),
            ("referenceTaskIds", &self.reference_task_ids),
        ] {
            if !values.is_empty() {
                row.insert(
                    key.into(),
                    Value::Array(values.iter().cloned().map(Value::String).collect()),
                );
            }
        }
        Value::Object(row)
    }
}
