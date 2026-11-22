//! AgentBridge-compatible filters and ordering, applied to authorized executions.
use super::*;
use crate::execution::Status;
const LIMIT: usize = 1000;

pub(super) fn list<R: Repository, A: TaskAccess>(
    tools: &TaskTools<'_, R, A>,
    arguments: &Object,
) -> Result<Object, HandlerError> {
    if arguments
        .keys()
        .any(|key| !["status", "codebase_id"].contains(&key.as_str()))
    {
        return Err(HandlerError::InvalidParams);
    }
    let status = match arguments.get("status") {
        None => None,
        Some(Value::String(status)) => Some(match status.as_str() {
            "pending" => Status::Pending,
            "working" => Status::Running,
            "completed" => Status::Completed,
            "failed" => Status::Failed,
            "cancelled" => Status::Cancelled,
            _ => return Err(HandlerError::InvalidParams),
        }),
        _ => return Err(HandlerError::InvalidParams),
    };
    let workspace = match arguments.get("codebase_id") {
        None => None,
        Some(Value::String(id)) if !id.is_empty() && id.chars().count() <= 1024 => Some(id),
        _ => return Err(HandlerError::InvalidParams),
    };
    let records = tools.tasks.list().map_err(|_| HandlerError::Unavailable)?;
    let epoch = Timestamp::from_epoch_seconds(0.0).map_err(|_| HandlerError::Unavailable)?;
    let mut visible = Vec::new();
    for task in records {
        match tools.access.check("tasks:read", task.id()) {
            Ok(()) => {}
            Err(AccessError::Forbidden) => continue,
            Err(AccessError::Unauthenticated) => return Err(HandlerError::Unauthorized),
            Err(AccessError::Unavailable) => return Err(HandlerError::Unavailable),
        }
        if status.is_some_and(|status| status != task.status()) {
            continue;
        }
        let Value::Object(row) = task.to_value() else {
            unreachable!()
        };
        if workspace.is_some_and(|id| row.get("codebase_id") != Some(&Value::String(id.clone()))) {
            continue;
        }
        let Some(Value::Number(priority)) = row.get("priority") else {
            return Err(HandlerError::Unavailable);
        };
        let priority = priority
            .as_str()
            .parse::<i64>()
            .map_err(|_| HandlerError::Unavailable)?;
        let created =
            Timestamp::from_value(row.get("created_at").ok_or(HandlerError::Unavailable)?)
                .map_err(|_| HandlerError::Unavailable)?;
        visible.push((
            priority,
            created.elapsed_utc_micros(&epoch),
            task.id().to_owned(),
            Value::Object(row),
        ));
    }
    visible.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let truncated = visible.len() > LIMIT;
    visible.truncate(LIMIT);
    Ok(output(
        false,
        Object::from([
            ("count".into(), Value::from(visible.len() as u64)),
            (
                "tasks".into(),
                Value::Array(visible.into_iter().map(|entry| entry.3).collect()),
            ),
            ("truncated".into(), Value::Bool(truncated)),
        ]),
    ))
}

pub(super) fn definition() -> Value {
    Value::Object(Object::from([
        ("name".into(), Value::String("list_tasks".into())),
        ("description".into(), Value::String("List up to 1000 authorized executions by descending priority and oldest creation time, optionally filtered by status or workspace (codebase_id).".into())),
        ("inputSchema".into(), json::parse(r#"{"type":"object","properties":{"status":{"type":"string","enum":["pending","working","completed","failed","cancelled"]},"codebase_id":{"type":"string","minLength":1,"maxLength":1024}},"additionalProperties":false}"#).expect("static schema")),
    ]))
}
