//! Current A2A request codecs; tenant fields never establish authenticated scope.
use super::{
    Message, ModelError, WireModel, error, fields, identifier, metadata, optional_string,
    put_metadata, strings,
};
use crate::json::{Object, Value};
#[derive(Clone, Debug, PartialEq)]
pub struct SendMessageRequest {
    pub tenant: Option<String>,
    pub message: Message,
    pub configuration: Option<SendConfiguration>,
    pub metadata: Option<Object>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SendConfiguration {
    pub accepted_output_modes: Vec<String>,
    pub push_notification: Option<PushConfiguration>,
    pub history_length: Option<i32>,
    pub return_immediately: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct PushConfiguration {
    pub tenant: Option<String>,
    pub id: Option<String>,
    pub task_id: Option<String>,
    pub url: String,
    pub token: Option<String>,
    pub authentication: Option<Authentication>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Authentication {
    pub scheme: String,
    pub credentials: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct GetTaskRequest {
    pub tenant: Option<String>,
    pub id: String,
    pub history_length: Option<i32>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CancelTaskRequest {
    pub tenant: Option<String>,
    pub id: String,
    /// Caller-provided context, never an identity or permission source.
    pub metadata: Option<Object>,
}
impl WireModel for CancelTaskRequest {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(value, "cancel", &["tenant", "id", "metadata"], &[])?;
        Ok(Self {
            tenant: optional_string(&row, "tenant")?,
            id: identifier(&row, "id")?,
            metadata: metadata(&row)?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([("id".into(), Value::String(self.id.clone()))]);
        put_string(&mut row, "tenant", &self.tenant);
        put_metadata(&mut row, &self.metadata);
        Value::Object(row)
    }
}
impl WireModel for SendMessageRequest {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "request",
            &["tenant", "message", "configuration", "metadata"],
            &[],
        )?;
        Ok(Self {
            tenant: optional_string(&row, "tenant")?,
            message: Message::from_value(
                row.get("message")
                    .ok_or_else(|| error("message", "required"))?,
            )?,
            configuration: optional_model(&row, "configuration")?,
            metadata: metadata(&row)?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([("message".into(), self.message.to_value())]);
        put_string(&mut row, "tenant", &self.tenant);
        if let Some(value) = &self.configuration {
            row.insert("configuration".into(), value.to_value());
        }
        put_metadata(&mut row, &self.metadata);
        Value::Object(row)
    }
}
impl WireModel for SendConfiguration {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "configuration",
            &[
                "acceptedOutputModes",
                "taskPushNotificationConfig",
                "historyLength",
                "returnImmediately",
            ],
            &[
                ("accepted_output_modes", "acceptedOutputModes"),
                (
                    "task_push_notification_config",
                    "taskPushNotificationConfig",
                ),
                ("history_length", "historyLength"),
                ("return_immediately", "returnImmediately"),
            ],
        )?;
        let return_immediately = match row.get("returnImmediately") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            _ => return Err(error("returnImmediately", "expected boolean")),
        };
        Ok(Self {
            accepted_output_modes: strings(&row, "acceptedOutputModes")?,
            push_notification: optional_model(&row, "taskPushNotificationConfig")?,
            history_length: history_length(&row)?,
            return_immediately,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::new();
        if !self.accepted_output_modes.is_empty() {
            row.insert(
                "acceptedOutputModes".into(),
                Value::Array(
                    self.accepted_output_modes
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }
        if let Some(value) = &self.push_notification {
            row.insert("taskPushNotificationConfig".into(), value.to_value());
        }
        if let Some(value) = self.history_length {
            row.insert("historyLength".into(), Value::from(i64::from(value)));
        }
        if self.return_immediately {
            row.insert("returnImmediately".into(), Value::Bool(true));
        }
        Value::Object(row)
    }
}
impl WireModel for PushConfiguration {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "pushNotification",
            &["tenant", "id", "taskId", "url", "token", "authentication"],
            &[("task_id", "taskId")],
        )?;
        Ok(Self {
            tenant: optional_string(&row, "tenant")?,
            id: optional_string(&row, "id")?,
            task_id: optional_string(&row, "taskId")?,
            url: identifier(&row, "url")?,
            token: optional_string(&row, "token")?,
            authentication: optional_model(&row, "authentication")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([("url".into(), Value::String(self.url.clone()))]);
        for (key, value) in [
            ("tenant", &self.tenant),
            ("id", &self.id),
            ("taskId", &self.task_id),
            ("token", &self.token),
        ] {
            put_string(&mut row, key, value);
        }
        if let Some(value) = &self.authentication {
            row.insert("authentication".into(), value.to_value());
        }
        Value::Object(row)
    }
}
impl WireModel for Authentication {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(value, "authentication", &["scheme", "credentials"], &[])?;
        Ok(Self {
            scheme: identifier(&row, "scheme")?,
            credentials: optional_string(&row, "credentials")?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([("scheme".into(), Value::String(self.scheme.clone()))]);
        put_string(&mut row, "credentials", &self.credentials);
        Value::Object(row)
    }
}
impl WireModel for GetTaskRequest {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "request",
            &["tenant", "id", "historyLength"],
            &[("history_length", "historyLength")],
        )?;
        Ok(Self {
            tenant: optional_string(&row, "tenant")?,
            id: identifier(&row, "id")?,
            history_length: history_length(&row)?,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([("id".into(), Value::String(self.id.clone()))]);
        put_string(&mut row, "tenant", &self.tenant);
        if let Some(value) = self.history_length {
            row.insert("historyLength".into(), Value::from(i64::from(value)));
        }
        Value::Object(row)
    }
}
fn optional_model<T: WireModel>(row: &Object, key: &str) -> Result<Option<T>, ModelError> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => T::from_value(value).map(Some),
    }
}
fn put_string(row: &mut Object, key: &str, value: &Option<String>) {
    if let Some(value) = value {
        row.insert(key.into(), Value::String(value.clone()));
    }
}
fn history_length(row: &Object) -> Result<Option<i32>, ModelError> {
    let text = match row.get("historyLength") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => n.as_str(),
        Some(Value::String(s)) => s,
        _ => return Err(error("historyLength", "nonnegative int32 required")),
    };
    super::integer::nonnegative_i32(text)
        .map(Some)
        .ok_or_else(|| error("historyLength", "nonnegative int32 required"))
}
