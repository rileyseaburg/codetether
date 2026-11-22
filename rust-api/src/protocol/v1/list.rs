use super::{ModelError, Task, TaskState, WireModel, error, fields, optional_string};
use crate::{
    json::{Object, Value},
    timestamp::ProtoTimestamp,
};
#[derive(Clone, Debug, PartialEq)]
pub struct ListTasksRequest {
    pub tenant: Option<String>,
    pub context_id: Option<String>,
    pub status: Option<TaskState>,
    pub page_size: i32,
    pub page_token: Option<String>,
    pub history_length: Option<i32>,
    pub status_timestamp_after: Option<ProtoTimestamp>,
    pub include_artifacts: bool,
}
pub struct ListTasksResponse {
    pub tasks: Vec<Task>,
    pub next_page_token: String,
    pub page_size: i32,
    pub total_size: i32,
}
impl WireModel for ListTasksRequest {
    fn from_value(value: &Value) -> Result<Self, ModelError> {
        let row = fields(
            value,
            "list",
            &[
                "tenant",
                "contextId",
                "status",
                "pageSize",
                "pageToken",
                "historyLength",
                "statusTimestampAfter",
                "includeArtifacts",
            ],
            &[
                ("context_id", "contextId"),
                ("page_size", "pageSize"),
                ("page_token", "pageToken"),
                ("history_length", "historyLength"),
                ("status_timestamp_after", "statusTimestampAfter"),
                ("include_artifacts", "includeArtifacts"),
            ],
        )?;
        let page_size = integer(&row, "pageSize")?.unwrap_or(50);
        if !(1..=100).contains(&page_size) {
            return Err(error("pageSize", "must be between 1 and 100"));
        }
        let status = match row.get("status") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == "TASK_STATE_UNSPECIFIED" => None,
            Some(Value::Number(n)) if n.as_str() == "0" => None,
            Some(value) => Some(TaskState::from_value(value)?),
        };
        let include_artifacts = match row.get("includeArtifacts") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            _ => return Err(error("includeArtifacts", "expected boolean")),
        };
        Ok(Self {
            tenant: optional_string(&row, "tenant")?,
            context_id: optional_string(&row, "contextId")?,
            status,
            page_size,
            page_token: optional_string(&row, "pageToken")?,
            history_length: integer(&row, "historyLength")?,
            status_timestamp_after: optional_string(&row, "statusTimestampAfter")?
                .map(|s| {
                    ProtoTimestamp::parse(&s)
                        .map_err(|_| error("statusTimestampAfter", "invalid timestamp"))
                })
                .transpose()?,
            include_artifacts,
        })
    }
    fn to_value(&self) -> Value {
        let mut row = Object::from([
            ("pageSize".into(), Value::from(i64::from(self.page_size))),
            (
                "includeArtifacts".into(),
                Value::Bool(self.include_artifacts),
            ),
        ]);
        for (key, value) in [
            ("tenant", &self.tenant),
            ("contextId", &self.context_id),
            ("pageToken", &self.page_token),
        ] {
            if let Some(value) = value {
                row.insert(key.into(), Value::String(value.clone()));
            }
        }
        if let Some(value) = self.status {
            row.insert("status".into(), value.to_value());
        }
        if let Some(value) = self.history_length {
            row.insert("historyLength".into(), Value::from(i64::from(value)));
        }
        if let Some(value) = &self.status_timestamp_after {
            row.insert(
                "statusTimestampAfter".into(),
                Value::String(value.as_str().into()),
            );
        }
        Value::Object(row)
    }
}
impl ListTasksResponse {
    pub fn to_value(&self) -> Value {
        Value::Object(Object::from([
            (
                "tasks".into(),
                Value::Array(self.tasks.iter().map(WireModel::to_value).collect()),
            ),
            (
                "nextPageToken".into(),
                Value::String(self.next_page_token.clone()),
            ),
            ("pageSize".into(), Value::from(i64::from(self.page_size))),
            ("totalSize".into(), Value::from(i64::from(self.total_size))),
        ]))
    }
}
fn integer(row: &Object, key: &'static str) -> Result<Option<i32>, ModelError> {
    let text = match row.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => n.as_str(),
        Some(Value::String(s)) => s,
        _ => return Err(error(key, "expected nonnegative int32")),
    };
    super::integer::nonnegative_i32(text)
        .map(Some)
        .ok_or_else(|| error(key, "expected nonnegative int32"))
}
