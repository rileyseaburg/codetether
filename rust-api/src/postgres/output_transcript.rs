//! Project Forgejo output into tenant-owned transcripts in the output transaction.
use super::{
    Session,
    execution_claim::{Error, one, text},
    task_output::Chunk,
};
use crate::json::{self, Object, Value};

pub(super) fn record(
    conn: &mut Session,
    task: &Object,
    chunk: &Chunk<'_>,
    receipt: &Object,
    now: &str,
) -> Result<(), Error> {
    let Some(Value::Object(metadata)) = task.get("metadata") else {
        return Ok(());
    };
    if metadata.get("source") != Some(&Value::String("forgejo-webhook".into())) {
        return Ok(());
    }
    let forgejo_id = match metadata.get("forgejo_agent_task_id") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
        Some(Value::String(s)) => s.parse::<u64>().ok(),
        _ => None,
    };
    if forgejo_id.is_none_or(|id| id == 0) {
        return Ok(());
    }
    // Preserve typed events even when the worker has no accompanying narration.
    if chunk.output.is_empty() && chunk.event.is_none() {
        return Ok(());
    }
    let id = text(task, "id")?.ok_or(Error::Unavailable)?;
    let tenant = text(task, "tenant_id")?.ok_or(Error::Forbidden)?;
    let derived = format!("task-{id}");
    let session = text(task, "session_id")?
        .filter(|s| !s.is_empty())
        .or(text(metadata, "session_id")?.filter(|s| !s.is_empty()))
        .unwrap_or(&derived);
    if session.len() > 2048 || session.contains('\0') {
        return Err(Error::Invalid);
    }
    let workspace = text(task, "workspace_id")?;
    if let Some(workspace) = workspace
        && one(conn,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE", &[Some(workspace),Some(tenant)])?.is_none() {
            return Err(Error::Forbidden);
    }
    let title = text(task, "title")?
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    let found = one(
        conn,
        include_str!("../../sql/ensure_output_session.sql"),
        &[
            Some(session),
            workspace,
            Some(tenant),
            Some(&title),
            Some(now),
        ],
    )?;
    if found.is_none() {
        return Err(Error::Forbidden);
    }
    let (role, tools) = structured(chunk.event);
    let tools = json::encode(&tools);
    let Some(Value::Number(cursor)) = receipt.get("cursor") else {
        return Err(Error::Unavailable);
    };
    let message_id = format!("task-output:{}:{id}:{}", id.len(), cursor.as_str());
    let model = text(metadata, "model_ref")?.unwrap_or("");
    one(conn,"WITH inserted AS (INSERT INTO session_messages(id,session_id,role,content,model,tool_calls,created_at) VALUES ($1,$2,$3,$4,$5,$6::jsonb,$7::timestamptz) RETURNING id) SELECT jsonb_build_object('id',id) FROM inserted",
        &[Some(&message_id),Some(session),Some(role),Some(chunk.output),Some(model),Some(&tools),Some(now)])?.ok_or(Error::Unavailable)?;
    if text(task, "session_id")?.is_none_or(str::is_empty)
        && text(metadata, "session_id")?.is_none_or(str::is_empty)
    {
        one(conn,"WITH updated AS (UPDATE tasks SET metadata=COALESCE(metadata,'{}'::jsonb)||jsonb_build_object('session_id',$2::text) WHERE id=$1 RETURNING id) SELECT jsonb_build_object('id',id) FROM updated",&[Some(id),Some(session)])?.ok_or(Error::Unavailable)?;
    }
    Ok(())
}

fn structured(event: Option<&Object>) -> (&'static str, Value) {
    let Some(event) = event else {
        return ("assistant", Value::Array(vec![]));
    };
    let Some(Value::String(kind)) = event.get("type") else {
        return ("assistant", Value::Array(vec![]));
    };
    let Some(Value::Object(payload)) = event.get("payload") else {
        return ("assistant", Value::Array(vec![]));
    };
    if kind.trim().is_empty() {
        return ("assistant", Value::Array(vec![]));
    }
    let mut payload = payload.clone();
    // The envelope owns the type; a payload field must not overwrite it.
    payload.insert(
        "codetether_event_type".into(),
        Value::String(kind.trim().into()),
    );
    (
        if kind.trim() == "agent.reasoning" {
            "reasoning"
        } else {
            "assistant"
        },
        Value::Array(vec![Value::Object(payload)]),
    )
}
