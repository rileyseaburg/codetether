//! Durable cancellation intent; requesting cancellation never marks a run terminal.
use super::{
    Session,
    execution_claim::{Error, one, rows, text},
};
use crate::{
    ids::Uuid,
    json::{Object, Value},
};

/// The caller holds the task/run locks and has authorized cancellation.
/// Ignore unclaimed or terminal runs: those follow their existing transitions.
pub(super) fn request_on(c: &mut Session, task: &Object, run: &Object) -> Result<bool, Error> {
    if text(task, "status")? != Some("running") || text(run, "status")? != Some("running") {
        return Ok(false);
    }
    let Some(worker) = text(run, "lease_owner")?.filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    if text(task, "worker_id")? != Some(worker) {
        return Err(Error::Conflict);
    }
    let task_id = text(task, "id")?.ok_or(Error::Conflict)?;
    let run_id = text(run, "id")?.ok_or(Error::Conflict)?;
    let tenant = text(task, "tenant_id")?.ok_or(Error::Conflict)?;
    if text(run, "task_id")? != Some(task_id) || text(run, "tenant_id")? != Some(tenant) {
        return Err(Error::Forbidden);
    }
    let attempt = match run.get("resume_attempt") {
        None | Some(Value::Null) => 0,
        Some(Value::Number(n)) => n.as_str().parse::<u32>().map_err(|_| Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let active = rows(
        c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status IN ('queued','running','needs_input') ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(task_id)],
    )?;
    if active.len() != 1 || text(&active[0], "id")? != Some(run_id) {
        return Err(Error::Conflict);
    }
    let id = Uuid::generate()
        .map_err(|_| Error::Unavailable)?
        .hyphenated();
    let attempt = attempt.to_string();
    let inserted=one(c,"WITH inserted AS (INSERT INTO execution_cancellation_requests(id,tenant_id,task_id,run_id,worker_id,resume_attempt) VALUES($1,$2,$3,$4,$5,$6::integer) ON CONFLICT (tenant_id,run_id,resume_attempt) DO NOTHING RETURNING id) SELECT to_jsonb(inserted) FROM inserted",&[Some(&id),Some(tenant),Some(task_id),Some(run_id),Some(worker),Some(&attempt)])?.is_some();
    let saved=one(c,"SELECT to_jsonb(r) FROM execution_cancellation_requests r WHERE tenant_id=$1 AND run_id=$2 AND resume_attempt=$3::integer FOR UPDATE",&[Some(tenant),Some(run_id),Some(&attempt)])?.ok_or(Error::Conflict)?;
    if text(&saved, "worker_id")? != Some(worker)
        || text(&saved, "task_id")? != Some(task_id)
        || saved.get("acknowledged_at") != Some(&Value::Null)
    {
        return Err(Error::Conflict);
    }
    Ok(inserted)
}
