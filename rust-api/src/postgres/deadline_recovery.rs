//! Fail unclaimed work atomically after its routing deadline.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows, text},
    stuck_recovery::Outcome,
};
use crate::{
    execution::AgentTask,
    json::{Object, Value},
    timestamp::Timestamp,
};

/// Caller holds the task lock and has established the task's verified tenant.
pub(super) fn recover_locked(
    c: &mut Session,
    task: &Object,
    tenant: &str,
    now: &Timestamp,
    authorize: impl Fn() -> bool,
) -> Result<Option<Outcome>, Error> {
    let id = text(task, "id")?.ok_or(Error::Unavailable)?;
    if text(task, "tenant_id")? != Some(tenant) {
        return Err(Error::Forbidden);
    }
    let active = rows(
        c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status IN ('queued','running','needs_input') ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(id)],
    )?;
    if active.len() != 1 {
        return if active.is_empty() {
            Ok(None)
        } else {
            Err(Error::Conflict)
        };
    }
    let run = &active[0];
    if text(run, "tenant_id")?.is_some_and(|t| t != tenant) {
        return Err(Error::Forbidden);
    }
    if text(run, "status")? != Some("queued") || text(run, "lease_owner")?.is_some() {
        return Ok(None);
    }
    let Some(deadline) = run.get("deadline_at").filter(|v| **v != Value::Null) else {
        return Ok(None);
    };
    let deadline = Timestamp::from_value(deadline).map_err(|_| Error::Unavailable)?;
    if now.elapsed_utc_micros(&deadline) < 0 {
        return Ok(None);
    }
    let run_id = text(run, "id")?.ok_or(Error::Unavailable)?;
    let date = now.isoformat();
    let message = "Deadline exceeded: no matching worker claimed task before deadline";
    c.query("UPDATE task_runs SET status='failed',lease_owner=NULL,lease_expires_at=NULL,completed_at=$2::timestamptz,updated_at=$2::timestamptz,routing_failed_at=$2::timestamptz,routing_failure_reason=$3,last_error=$3 WHERE id=$1",&[Some(run_id),Some(&date),Some(message)]).map_err(|_|Error::Unavailable)?;
    c.query(
        include_str!("../../sql/recovery_failure_notification.sql"),
        &[Some(run_id), Some(tenant), None],
    )
    .map_err(|_| Error::Unavailable)?;
    let changed=one(c,"WITH t AS (UPDATE tasks SET status='failed',worker_id=NULL,retry_available_at=NULL,completed_at=$3::timestamptz,updated_at=$3::timestamptz,error=$4 WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(t) FROM t",&[Some(id),Some(tenant),Some(&date),Some(message)])?.ok_or(Error::Unavailable)?;
    super::decision_audit::settle_task(c, tenant, id)?;
    let task = AgentTask::from_row(&changed, now).map_err(|_| Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(Outcome {
        task,
        resumed: false,
        failed: true,
    }))
}
