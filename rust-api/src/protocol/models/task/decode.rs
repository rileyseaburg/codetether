use super::super::{ModelError, WireModel, fields::*};
use super::{OperationalStatus, Progress, Task};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};

fn timestamp(
    value: Option<&Value>,
    field: &'static str,
    default: &Timestamp,
) -> Result<Timestamp, ModelError> {
    match value {
        None => Ok(default.clone()),
        Some(value) => Timestamp::from_value(value).map_err(|_| error(field, "invalid timestamp")),
    }
}

impl Task {
    /// Decode a Task using a supplied default clock value for missing dates.
    pub fn from_value_at(value: &Value, now: &Timestamp) -> Result<Self, ModelError> {
        let fields = object(value, "task")?;
        let state = string(fields.get("status"), "status", None)?;
        Ok(Self {
            id: string(fields.get("id"), "id", None)?,
            context_id: optional_string(get(fields, "context_id", "contextId"), "contextId")?,
            status: OperationalStatus::parse(&state)
                .ok_or_else(|| error("status", "invalid status"))?,
            artifacts: models(fields.get("artifacts"), "artifacts")?,
            history: models(fields.get("history"), "history")?,
            metadata: match get(fields, "task_metadata", "metadata") {
                None => Object::new(),
                Some(value) => object(value, "metadata")?.clone(),
            },
            created_at: timestamp(fields.get("created_at"), "created_at", now)?,
            updated_at: timestamp(fields.get("updated_at"), "updated_at", now)?,
            title: optional_string(fields.get("title"), "title")?,
            description: optional_string(fields.get("description"), "description")?,
            progress: match fields.get("progress") {
                None | Some(Value::Null) => None,
                Some(value) => Some(Progress::parse(value)?),
            },
            messages: match fields.get("messages") {
                None | Some(Value::Null) => None,
                value => Some(models(value, "messages")?),
            },
            worker_id: optional_string(fields.get("worker_id"), "worker_id")?,
            claimed_at: match fields.get("claimed_at") {
                None | Some(Value::Null) => None,
                value => Some(timestamp(value, "claimed_at", now)?),
            },
            model_ref: optional_string(fields.get("model_ref"), "model_ref")?,
            subcall_model_ref: optional_string(
                fields.get("subcall_model_ref"),
                "subcall_model_ref",
            )?,
            resolved_subcall_model_ref: optional_string(
                fields.get("resolved_subcall_model_ref"),
                "resolved_subcall_model_ref",
            )?,
            resolved_subcall_source: optional_string(
                fields.get("resolved_subcall_source"),
                "resolved_subcall_source",
            )?,
            resolved_subcall_warning: optional_string(
                fields.get("resolved_subcall_warning"),
                "resolved_subcall_warning",
            )?,
        })
    }
}

impl WireModel for Task {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let now = Timestamp::now_naive_utc().map_err(|_| error("clock", "clock out of range"))?;
        Self::from_value_at(value, &now)
    }
    fn to_value(&self) -> Value {
        self.operational_value()
    }
}
