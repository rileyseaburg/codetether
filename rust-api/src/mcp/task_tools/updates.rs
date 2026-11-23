//! Authorized task changes from durable update timestamps, not process memory.
use super::*;
use std::collections::BTreeSet;
const LIMIT: usize = 1000;

pub(super) fn definition() -> Value {
    json::parse(r#"{"name":"get_task_updates","description":"Read up to 1000 authorized task updates, newest update first. since_timestamp is an exclusive UTC-normalized cutoff. Narrow task_ids if truncated; this is a snapshot, not an event log.","inputSchema":{"type":"object","properties":{"since_timestamp":{"type":"string","maxLength":128},"task_ids":{"type":"array","maxItems":1000,"items":{"type":"string","minLength":1,"maxLength":1024},"uniqueItems":true}},"additionalProperties":false}}"#).expect("static update schema")
}
pub(super) fn list<R: Repository, A: TaskAccess>(
    tools: &TaskTools<'_, R, A>,
    args: &Object,
) -> Result<Object, HandlerError> {
    if args
        .keys()
        .any(|key| !matches!(key.as_str(), "since_timestamp" | "task_ids"))
    {
        return Err(HandlerError::InvalidParams);
    }
    let since = match args.get("since_timestamp") {
        None => None,
        Some(value @ Value::String(s)) if s.len() <= 128 => {
            Some(Timestamp::from_value(value).map_err(|_| HandlerError::InvalidParams)?)
        }
        _ => return Err(HandlerError::InvalidParams),
    };
    let mut ids = BTreeSet::new();
    if let Some(value) = args.get("task_ids") {
        let Value::Array(values) = value else {
            return Err(HandlerError::InvalidParams);
        };
        if values.len() > LIMIT {
            return Err(HandlerError::InvalidParams);
        }
        for value in values {
            let Value::String(id) = value else {
                return Err(HandlerError::InvalidParams);
            };
            if id.is_empty()
                || id.chars().count() > 1024
                || id.chars().any(char::is_control)
                || !ids.insert(id.as_str())
            {
                return Err(HandlerError::InvalidParams);
            }
        }
    }
    let tasks = tools.tasks.list().map_err(|_| HandlerError::Unavailable)?;
    if tasks.len() > 4096 {
        return Err(HandlerError::Unavailable);
    }
    let epoch = Timestamp::from_epoch_seconds(0.0).map_err(|_| HandlerError::Unavailable)?;
    let mut updates = Vec::new();
    for task in tasks {
        if !ids.is_empty() && !ids.contains(task.id()) {
            continue;
        }
        match tools.access.check("tasks:read", task.id()) {
            Ok(()) => (),
            Err(AccessError::Forbidden) => continue,
            Err(AccessError::Unauthenticated) => return Err(HandlerError::Unauthorized),
            Err(AccessError::Unavailable) => return Err(HandlerError::Unavailable),
        }
        if since
            .as_ref()
            .is_some_and(|since| task.updated_at().elapsed_utc_micros(since) <= 0)
        {
            continue;
        }
        let Value::Object(fields) = task.to_value() else {
            unreachable!()
        };
        let mut row = Object::from([
            ("task_id".into(), Value::String(task.id().into())),
            (
                "updated_at".into(),
                Value::String(task.updated_at().isoformat()),
            ),
        ]);
        for (target, source) in [
            ("title", "title"),
            ("description", "prompt"),
            ("status", "status"),
            ("created_at", "created_at"),
            ("codebase_id", "codebase_id"),
            ("agent_type", "agent_type"),
            ("priority", "priority"),
        ] {
            row.insert(
                target.into(),
                fields.get(source).cloned().unwrap_or(Value::Null),
            );
        }
        if task.status() == crate::execution::Status::Running {
            row.insert("status".into(), Value::String("working".into()));
        }
        updates.push((
            task.updated_at().elapsed_utc_micros(&epoch),
            task.id().to_owned(),
            Value::Object(row),
        ));
    }
    updates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let truncated = updates.len() > LIMIT;
    updates.truncate(LIMIT);
    let body = Object::from([
        ("success".into(), Value::Bool(true)),
        ("total".into(), Value::from(updates.len() as u64)),
        ("truncated".into(), Value::Bool(truncated)),
        (
            "updates".into(),
            Value::Array(updates.into_iter().map(|entry| entry.2).collect()),
        ),
    ]);
    if json::encode(&Value::Object(body.clone())).len() > 900000 {
        return Err(HandlerError::Unavailable);
    }
    Ok(output(false, body))
}
