//! Cancel queued review work and request acknowledged termination of running chunks.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::{execution::AgentTask, json::Value, timestamp::Timestamp};
/// Returned snapshots may still be running: the caller must await their cancellation ACK.
pub fn cancel(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    keep_owner: bool,
    now: &Timestamp,
    authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Vec<AgentTask>, Error> {
    cancel_mode(config, scope, attempt, keep_owner, now, false, authorize)
}
/// Cancel only when every unfinished chunk is unclaimed. A Conflict leaves
/// all tasks, runs and owner state unchanged; it is not a termination receipt.
pub fn cancel_unclaimed(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    now: &Timestamp,
    authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Vec<AgentTask>, Error> {
    cancel_mode(config, scope, attempt, false, now, true, authorize)
}
fn cancel_mode(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    keep_owner: bool,
    now: &Timestamp,
    unclaimed_only: bool,
    authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Vec<AgentTask>, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let changed = cancel_on(
        &mut c,
        scope,
        attempt,
        keep_owner,
        now,
        unclaimed_only,
        authorize,
    )?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(changed)
}
pub(super) fn cancel_unclaimed_on(
    c: &mut super::Session,
    scope: &Scope<'_>,
    attempt: u64,
    now: &Timestamp,
    authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Vec<AgentTask>, Error> {
    cancel_on(c, scope, attempt, false, now, true, authorize)
}
fn cancel_on(
    c: &mut super::Session,
    scope: &Scope<'_>,
    attempt: u64,
    keep_owner: bool,
    now: &Timestamp,
    unclaimed_only: bool,
    mut authorize: impl FnMut(&crate::json::Object) -> Result<(), Error>,
) -> Result<Vec<AgentTask>, Error> {
    let owner = snapshots::owner(c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    let terminal_owner =
        unclaimed_only && matches!(text(&owner, "status")?, Some("completed" | "failed"));
    if attempt == 0
        || match meta.get("review_attempt") {
            Some(value) => value != &attempt.into(),
            None => attempt != 1,
        }
        || (!terminal_owner
            && !matches!(
                text(&owner, "status")?,
                Some("working" | "pending" | "running" | "cancelled")
            ))
    {
        return Err(Error::Conflict);
    }
    if keep_owner && text(&owner, "status")? == Some("cancelled") {
        return Err(Error::Conflict);
    }
    let journal = rows(
        c,
        "SELECT to_jsonb(j) FROM forgejo_review_chunk_admissions j WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint ORDER BY chunk_index LIMIT 129",
        &[
            Some(scope.tenant),
            Some(scope.owner),
            Some(&attempt.to_string()),
        ],
    )?;
    if journal.len() > 128 {
        return Err(Error::Conflict);
    }
    let mut changed = Vec::new();
    let mut pending = false;
    let mut authorized = Vec::new();
    let date = now.isoformat();
    for entry in journal {
        let id = text(&entry, "task_id")?.ok_or(Error::Invalid)?;
        let run = text(&entry, "run_id")?.ok_or(Error::Invalid)?;
        let task = one(
            c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(id), Some(scope.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        authorize(&task)?;
        let Some(Value::Object(meta)) = task.get("metadata") else {
            return Err(Error::Invalid);
        };
        if text(meta, "review_owner_id")? != Some(scope.owner)
            || meta.get("review_attempt") != Some(&attempt.into())
            || text(meta, "repo")? != Some(scope.repository)
            || text(meta, "pr_head_sha")? != Some(scope.head)
            || meta.get("pr_number") != Some(&scope.number.into())
            || text(meta, "workflow_stage")? != Some("review_chunk")
        {
            return Err(Error::Conflict);
        }
        if unclaimed_only {
            let runs = rows(
                c,
                "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND (id=$2 OR status IN ('queued','running','needs_input')) ORDER BY id LIMIT 3 FOR UPDATE",
                &[Some(id), Some(run)],
            )?;
            if runs.len() != 1
                || text(&runs[0], "id")? != Some(run)
                || text(&runs[0], "tenant_id")? != Some(scope.tenant)
            {
                return Err(Error::Conflict);
            }
            let task_status = text(&task, "status")?.ok_or(Error::Conflict)?;
            let run_status = text(&runs[0], "status")?.ok_or(Error::Conflict)?;
            if terminal_owner && !matches!(task_status, "completed" | "failed" | "cancelled") {
                return Err(Error::Conflict);
            }
            if matches!(task_status, "completed" | "failed" | "cancelled") {
                if run_status != task_status {
                    return Err(Error::Conflict);
                }
            } else if !matches!(task_status, "pending" | "queued")
                || run_status != "queued"
                || text(&runs[0], "lease_owner")?.is_some()
                || text(&runs[0], "lease_expires_at")?.is_some()
            {
                return Err(Error::Conflict);
            }
        }
        if terminal_owner || matches!(text(&task, "status")?, Some("completed" | "failed")) {
            let running = rows(
                c,
                "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status='running' LIMIT 1 FOR UPDATE",
                &[Some(id)],
            )?;
            if !running.is_empty() {
                return Err(Error::Conflict);
            }
            authorized.push(task);
            continue;
        }
        if !matches!(
            text(&task, "status")?,
            Some(
                "pending"
                    | "queued"
                    | "assigned"
                    | "running"
                    | "working"
                    | "in_progress"
                    | "cancelled"
            )
        ) {
            return Err(Error::Conflict);
        }
        let active = rows(
            c,
            "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND (id=$2 OR status IN ('queued','running','needs_input')) ORDER BY id LIMIT 3 FOR UPDATE",
            &[Some(id), Some(run)],
        )?;
        if active.len() != 1
            || text(&active[0], "id")? != Some(run)
            || text(&active[0], "tenant_id")? != Some(scope.tenant)
        {
            return Err(Error::Conflict);
        }
        if text(&active[0], "status")? == Some("running") {
            if text(&task, "status")? != Some("running")
                || text(&active[0], "lease_owner")?.is_none_or(str::is_empty)
            {
                return Err(Error::Conflict);
            }
            super::execution_cancellation::request_on(c, &task, &active[0])?;
            pending = true;
            changed.push(AgentTask::from_row(&task, now).map_err(|_| Error::Invalid)?);
            authorized.push(task);
            continue;
        }
        c.query("UPDATE task_runs SET status='cancelled',completed_at=$3::timestamptz,updated_at=$3::timestamptz,lease_owner=NULL,lease_expires_at=NULL WHERE id=$1 AND tenant_id=$2 AND status IN ('queued','running','needs_input')",&[Some(run),Some(scope.tenant),Some(&date)]).map_err(|_|Error::Unavailable)?;
        let updated=one(c,"WITH t AS (UPDATE tasks SET status='cancelled',completed_at=COALESCE(completed_at,$3::timestamptz),updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(t) FROM t",&[Some(id),Some(scope.tenant),Some(&date)])?.ok_or(Error::Conflict)?;
        super::decision_audit::settle_task(c, scope.tenant, id)?;
        changed.push(AgentTask::from_row(&updated, now).map_err(|_| Error::Invalid)?);
        authorized.push(updated);
    }
    // A finished owner is shared evidence. Once all its admitted runs are
    // terminal, cancellation may detach the waiting workflow without changing
    // that evidence or converting successful work to cancelled work.
    if terminal_owner {
        authorize(&owner)?;
        for task in &authorized {
            authorize(task)?;
        }
        return Ok(changed);
    }
    // This fence also prevents fresh chunk admission after keep-owner cancellation.
    c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('review_chunks_cancelled_attempt',$3::bigint),updated_at=$4::timestamptz WHERE id=$1 AND tenant_id=$2",&[Some(scope.owner),Some(scope.tenant),Some(&attempt.to_string()),Some(&date)]).map_err(|_|Error::Unavailable)?;
    if pending {
        c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('review_chunks_cancel_pending_attempt',$3::bigint) WHERE id=$1 AND tenant_id=$2", &[Some(scope.owner),Some(scope.tenant),Some(&attempt.to_string())]).map_err(|_|Error::Unavailable)?;
    } else {
        c.query("UPDATE tasks SET metadata=metadata - 'review_chunks_cancel_pending_attempt' WHERE id=$1 AND tenant_id=$2", &[Some(scope.owner),Some(scope.tenant)]).map_err(|_|Error::Unavailable)?;
    }
    if !keep_owner {
        c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('review_owner_cancel_requested_attempt',$3::bigint) WHERE id=$1 AND tenant_id=$2", &[Some(scope.owner),Some(scope.tenant),Some(&attempt.to_string())]).map_err(|_|Error::Unavailable)?;
    }
    if !keep_owner && !pending {
        c.query("UPDATE tasks SET status='cancelled',error='review_cancelled_or_stale',completed_at=COALESCE(completed_at,$3::timestamptz) WHERE id=$1 AND tenant_id=$2",&[Some(scope.owner),Some(scope.tenant),Some(&date)]).map_err(|_|Error::Unavailable)?;
        c.query("UPDATE forgejo_review_decisions SET state='cancelled' WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND state='pending'",&[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string())]).map_err(|_|Error::Unavailable)?;
    }
    authorize(&owner)?;
    for task in &authorized {
        authorize(task)?;
    }
    Ok(changed)
}
