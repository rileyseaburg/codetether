//! Agent-bridge execution records, distinct from A2A protocol Task objects.
pub mod cancel;
pub mod read;
pub mod repository;
pub mod store;
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    Queued,
    Assigned,
    Running,
    Completed,
    Failed,
    Cancelled,
}
impl Status {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "queued" => Self::Queued,
            "assigned" => Self::Assigned,
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Assigned => "assigned",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRecord,
    InvalidTimestamp,
    UnknownWorkspace,
}
/// Normalized legacy to_dict shape. Fields remain opaque where the Python
/// dataclass permits arbitrary values; identifiers and status are validated.
#[derive(Clone)]
pub struct AgentTask {
    fields: Object,
    updated_at: Timestamp,
    a2a_context_id: Option<String>,
}
impl AgentTask {
    /// Build a new execution record after routing, without committing it.
    /// Workspace lookup must use the caller's authorized tenant context.
    pub fn from_prepared(
        prepared: &crate::dispatch::Prepared,
        id: &str,
        now: &Timestamp,
        workspace_exists: impl FnOnce(&str) -> bool,
    ) -> Result<Self, Error> {
        if id.is_empty() {
            return Err(Error::InvalidRecord);
        }
        let arguments = &prepared.arguments;
        let workspace = match arguments.get("codebase_id") {
            None | Some(Value::Null) => Value::Null,
            Some(Value::String(s)) if s == "global" => Value::Null,
            Some(Value::String(s)) => {
                if s != "__pending__" && !workspace_exists(s) {
                    return Err(Error::UnknownWorkspace);
                }
                Value::String(s.clone())
            }
            _ => return Err(Error::InvalidRecord),
        };
        // Creation accepts submission fields only. Hydrating arbitrary fields
        // here would let a caller inject ownership or a terminal task state.
        let mut row = Object::new();
        for key in ["title", "prompt", "agent_type", "priority", "metadata"] {
            if let Some(value) = arguments.get(key) {
                row.insert(key.into(), value.clone());
            }
        }
        let mut metadata = match row.remove("metadata") {
            Some(Value::Object(metadata)) => metadata,
            _ => Object::new(),
        };
        for key in ["model", "model_ref"] {
            if !metadata.contains_key(key)
                && let Some(value) = arguments.get(key).filter(|v| truthy(v))
            {
                metadata.insert(key.into(), value.clone());
            }
        }
        row.insert("metadata".into(), Value::Object(metadata));
        row.insert("id".into(), Value::String(id.into()));
        row.insert("created_at".into(), Value::String(now.isoformat()));
        let mut task = Self::from_row(&row, now)?;
        task.fields.insert("codebase_id".into(), workspace);
        for key in ["model", "model_ref"] {
            // Routing may have resolved the model in metadata even when the
            // original submission had no model argument. Keep that decision
            // in the immediate worker payload as well as the durable record.
            if let Some(value) = arguments.get(key).filter(|value| truthy(value)) {
                task.fields.insert(key.into(), value.clone());
            }
        }
        task.fields.insert("model_used".into(), Value::Null);
        if !matches!(task.fields.get("target_agent_name"), Some(Value::String(value)) if !value.is_empty())
        {
            task.fields.insert("target_agent_name".into(), Value::Null);
        }
        Ok(task)
    }
    /// Payload the scheduled dispatcher supplies to worker notification.
    pub fn notification_value(&self) -> Value {
        let mut fields = Object::new();
        for key in [
            "id",
            "codebase_id",
            "title",
            "prompt",
            "agent_type",
            "priority",
            "metadata",
            "model",
            "model_ref",
            "target_agent_name",
            "created_at",
        ] {
            fields.insert(key.into(), self.fields[key].clone());
        }
        if let Value::Object(metadata) = &self.fields["metadata"]
            && let Some(Value::Array(capabilities)) = metadata.get("required_capabilities")
        {
            fields.insert(
                "required_capabilities".into(),
                Value::Array(capabilities.clone()),
            );
        }
        Value::Object(fields)
    }

    pub fn from_row(row: &Object, now: &Timestamp) -> Result<Self, Error> {
        let id = match row.get("id") {
            Some(Value::String(id)) => id.clone(),
            _ => return Err(Error::InvalidRecord),
        };
        let status = match row.get("status") {
            None => Status::Pending,
            Some(Value::String(s)) => Status::parse(s).ok_or(Error::InvalidRecord)?,
            _ => return Err(Error::InvalidRecord),
        };
        let metadata = match row.get("metadata") {
            Some(Value::Object(m)) => m.clone(),
            _ => Object::new(),
        };
        let workspace = row
            .get("workspace_id")
            .filter(|v| truthy(v))
            .or_else(|| row.get("codebase_id").filter(|v| truthy(v)))
            .cloned()
            .unwrap_or(Value::String("global".into()));
        let title = row
            .get("title")
            .cloned()
            .unwrap_or(Value::String(String::new()));
        let mut fields = Object::from([
            ("id".into(), Value::String(id)),
            ("codebase_id".into(), workspace),
            ("title".into(), title.clone()),
            ("prompt".into(), row.get("prompt").cloned().unwrap_or(title)),
            (
                "agent_type".into(),
                row.get("agent_type")
                    .cloned()
                    .unwrap_or(Value::String("build".into())),
            ),
            (
                "model".into(),
                metadata.get("model").cloned().unwrap_or(Value::Null),
            ),
            ("status".into(), Value::String(status.as_str().into())),
            (
                "priority".into(),
                row.get("priority").cloned().unwrap_or(0_i64.into()),
            ),
            (
                "created_at".into(),
                Value::String(
                    parse_time(row.get("created_at"))?
                        .unwrap_or_else(|| now.clone())
                        .isoformat(),
                ),
            ),
        ]);
        for key in ["started_at", "completed_at"] {
            fields.insert(
                key.into(),
                parse_time(row.get(key))?
                    .map(|t| Value::String(t.isoformat()))
                    .unwrap_or(Value::Null),
            );
        }
        for key in ["result", "error", "session_id", "worker_id"] {
            fields.insert(key.into(), row.get(key).cloned().unwrap_or(Value::Null));
        }
        for key in ["target_agent_name", "model_ref", "model_used"] {
            fields.insert(
                key.into(),
                metadata.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        fields.insert("metadata".into(), Value::Object(metadata));
        let updated_at = match row.get("updated_at") {
            None | Some(Value::Null) => {
                parse_time(fields.get("created_at"))?.ok_or(Error::InvalidTimestamp)?
            }
            Some(value @ Value::String(_)) => {
                parse_time(Some(value))?.ok_or(Error::InvalidTimestamp)?
            }
            Some(_) => return Err(Error::InvalidTimestamp),
        };
        let a2a_context_id = match row.get("a2a_context_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() && id.len() <= 1024
                && !id.chars().any(char::is_control) => Some(id.clone()),
            _ => return Err(Error::InvalidRecord),
        };
        Ok(Self { fields, updated_at, a2a_context_id })
    }
    pub fn a2a_context_id(&self) -> &str {
        self.a2a_context_id.as_deref().unwrap_or_else(|| self.id())
    }
    pub(crate) fn set_a2a_context(&mut self, context: String) {
        self.a2a_context_id = Some(context);
    }
    pub fn to_value(&self) -> Value {
        Value::Object(self.fields.clone())
    }
    /// Durable update time, kept separate from the legacy REST record shape.
    pub fn updated_at(&self) -> &Timestamp {
        &self.updated_at
    }
    pub fn id(&self) -> &str {
        let Value::String(id) = &self.fields["id"] else {
            unreachable!()
        };
        id
    }
    pub fn status(&self) -> Status {
        let Value::String(status) = &self.fields["status"] else {
            unreachable!()
        };
        Status::parse(status).unwrap()
    }
    /// Arguments for db_upsert_task, not evidence that an upsert occurred.
    pub fn database_values(&self, now: &Timestamp) -> Object {
        let Value::Object(mut metadata) = self.fields["metadata"].clone() else {
            unreachable!()
        };
        for key in ["model", "model_ref", "target_agent_name", "model_used"] {
            if truthy(&self.fields[key]) && !metadata.contains_key(key) {
                metadata.insert(key.into(), self.fields[key].clone());
            }
        }
        if truthy(&self.fields["session_id"]) {
            metadata.insert("session_id".into(), self.fields["session_id"].clone());
        }
        let mut record = Object::new();
        for key in [
            "id",
            "codebase_id",
            "title",
            "prompt",
            "agent_type",
            "status",
            "priority",
            "worker_id",
            "result",
            "error",
            "created_at",
            "started_at",
            "completed_at",
        ] {
            record.insert(key.into(), self.fields[key].clone());
        }
        record.insert("workspace_id".into(), self.fields["codebase_id"].clone());
        record.insert("metadata".into(), Value::Object(metadata));
        record.insert("updated_at".into(), Value::String(now.isoformat()));
        record
    }
    /// Apply bridge update semantics to a snapshot. Persistence must separately
    /// validate ownership and commit atomically before publishing this change.
    pub fn update(
        &mut self,
        status: Status,
        now: &Timestamp,
        result: Option<&str>,
        error: Option<&str>,
        session: Option<&str>,
        worker: Option<&str>,
    ) {
        self.updated_at = now.clone();
        self.fields
            .insert("status".into(), Value::String(status.as_str().into()));
        let time_key = match status {
            Status::Running => Some("started_at"),
            Status::Completed | Status::Failed | Status::Cancelled => Some("completed_at"),
            _ => None,
        };
        if let Some(key) = time_key
            && self.fields[key] == Value::Null
        {
            self.fields
                .insert(key.into(), Value::String(now.isoformat()));
        }
        for (key, value) in [
            ("result", result),
            ("error", error),
            ("session_id", session),
            ("worker_id", worker),
        ] {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                self.fields.insert(key.into(), Value::String(value.into()));
            }
        }
    }
    pub fn cancel_pending(&mut self, now: &Timestamp) -> bool {
        if !matches!(self.status(), Status::Pending | Status::Assigned) {
            return false;
        }
        self.updated_at = now.clone();
        self.fields
            .insert("status".into(), Value::String("cancelled".into()));
        self.fields
            .insert("completed_at".into(), Value::String(now.isoformat()));
        true
    }
}
fn parse_time(value: Option<&Value>) -> Result<Option<Timestamp>, Error> {
    match value {
        Some(Value::String(s)) => Timestamp::from_value(&Value::String(s.replace('Z', "+00:00")))
            .map(Some)
            .map_err(|_| Error::InvalidTimestamp),
        _ => Ok(None),
    }
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        Value::Number(n) => n.as_str().parse::<f64>().is_ok_and(|v| v != 0.0),
    }
}
