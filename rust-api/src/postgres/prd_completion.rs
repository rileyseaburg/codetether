//! Preserve PRD assistant replies atomically with lease-fenced task completion.
use super::{
    Session,
    execution_claim::{Error, one, text},
};
use crate::{
    ids::Uuid,
    json::{Object, Value},
};
pub(super) fn record(
    c: &mut Session,
    task: &Object,
    status: &str,
    result: Option<&str>,
    now: &str,
) -> Result<(), Error> {
    if status != "completed" {
        return Ok(());
    }
    let Some(result) = result.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let Some(Value::Object(metadata)) = task.get("metadata") else {
        return Ok(());
    };
    if metadata.get("prd_chat") != Some(&Value::Bool(true)) {
        return Ok(());
    }
    let Some(session) = text(metadata, "session_id")? else {
        return Ok(());
    };
    let workspace = text(task, "workspace_id")?.ok_or(Error::Forbidden)?;
    let tenant = text(task, "tenant_id")?.ok_or(Error::Forbidden)?;
    one(
        c,
        "SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(workspace), Some(tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    one(c,"SELECT jsonb_build_object('id',id) FROM sessions WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL) FOR UPDATE",&[Some(session),Some(workspace),Some(tenant)])?.ok_or(Error::Forbidden)?;
    let id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    c.query("INSERT INTO session_messages(id,session_id,role,content,created_at) VALUES($1,$2,'assistant',$3,$4::timestamptz)",&[Some(&id),Some(session),Some(result),Some(now)]).map_err(|_|Error::Unavailable)?;
    c.query(
        "UPDATE sessions SET updated_at=$2::timestamptz WHERE id=$1",
        &[Some(session), Some(now)],
    )
    .map_err(|_| Error::Unavailable)?;
    c.query("UPDATE prd_chat_sessions SET updated_at=$3::timestamptz WHERE workspace_id=$1 AND session_id=$2",&[Some(workspace),Some(session),Some(now)]).map_err(|_|Error::Unavailable)?;
    Ok(())
}
