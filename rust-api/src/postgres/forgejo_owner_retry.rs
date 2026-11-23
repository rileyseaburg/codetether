//! Durable retry signals. A consumed epoch starts exactly one next attempt.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::json::{Object, Value};
fn attempt(owner: &Object) -> Result<u64, Error> {
    let Some(Value::Object(m)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    match m.get("review_attempt") {
        None => Ok(1),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n < i64::MAX as u64)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
/// Called with the owner locked. Reconciliation updates never move this window.
pub(super) fn window_open(c: &mut super::Session, scope: &Scope<'_>) -> Result<bool, Error> {
    let row=one(c,"SELECT jsonb_build_object('open',COALESCE(completed_at+INTERVAL '7 days'>NOW(),false)) FROM tasks WHERE id=$1 AND tenant_id=$2",
        &[Some(scope.owner),Some(scope.tenant)])?.ok_or(Error::Conflict)?;
    Ok(row.get("open") == Some(&Value::Bool(true)))
}
pub fn request(
    config: &Config,
    scope: &Scope<'_>,
    epoch: u64,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    if epoch == 0 || epoch > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    let current = attempt(&owner)?;
    if matches!(
        text(&owner, "status")?,
        Some("completed" | "failed" | "cancelled")
    ) && !window_open(&mut c, scope)?
    {
        return Err(Error::Conflict);
    }
    if epoch <= current {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(current);
    }
    let row=one(&mut c,"WITH r AS (INSERT INTO forgejo_owner_retries(tenant_id,owner_task_id,requested_epoch) VALUES($1,$2,$3::bigint) ON CONFLICT(tenant_id,owner_task_id) DO UPDATE SET requested_epoch=GREATEST(forgejo_owner_retries.requested_epoch,EXCLUDED.requested_epoch),updated_at=NOW() RETURNING requested_epoch) SELECT to_jsonb(r) FROM r",
        &[Some(scope.tenant),Some(scope.owner),Some(&epoch.to_string())])?.ok_or(Error::Unavailable)?;
    let Some(Value::Number(value)) = row.get("requested_epoch") else {
        return Err(Error::Unavailable);
    };
    let accepted = value.as_str().parse().map_err(|_| Error::Unavailable)?;
    authorize(&owner)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(accepted)
}
pub fn activate(
    config: &Config,
    scope: &Scope<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<u64>, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    let current = attempt(&owner)?;
    if !matches!(
        text(&owner, "status")?,
        Some("completed" | "failed" | "cancelled")
    ) {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(None);
    }
    if !window_open(&mut c, scope)? {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(None);
    }
    let pending = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_owner_retries r WHERE tenant_id=$1 AND owner_task_id=$2 AND requested_epoch>consumed_epoch AND requested_epoch>$3::bigint FOR UPDATE",
        &[
            Some(scope.tenant),
            Some(scope.owner),
            Some(&current.to_string()),
        ],
    )?;
    if pending.is_none() {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(None);
    }
    // Include live runs even if a task's status was separately changed.
    let busy=one(&mut c,"SELECT jsonb_build_object('busy',EXISTS(SELECT 1 FROM tasks t WHERE t.tenant_id=$1 AND t.metadata->>'review_owner_id'=$2 AND (t.status IN ('pending','queued','assigned','running','working','in_progress') OR EXISTS(SELECT 1 FROM task_runs r WHERE r.task_id=t.id AND r.status IN ('queued','running','needs_input')))))",
        &[Some(scope.tenant),Some(scope.owner)])?.ok_or(Error::Unavailable)?;
    if busy.get("busy") == Some(&Value::Bool(true)) {
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(None);
    }
    let next = current
        .checked_add(1)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)?;
    c.query("UPDATE tasks SET status='working',result=NULL,error=NULL,completed_at=NULL,updated_at=NOW(),metadata=(metadata - ARRAY['review_context','review_manifest','review_safe_worker','review_chunks_cancelled_attempt','review_error_reason','review_verdict','review_published','review_chunk_task_ids','review_findings']::text[]) || jsonb_build_object('review_attempt',$3::bigint) WHERE tenant_id=$1 AND id=$2",
        &[Some(scope.tenant),Some(scope.owner),Some(&next.to_string())]).map_err(|_|Error::Unavailable)?;
    c.query("UPDATE forgejo_owner_retries SET consumed_epoch=requested_epoch,updated_at=NOW() WHERE tenant_id=$1 AND owner_task_id=$2",
        &[Some(scope.tenant),Some(scope.owner)]).map_err(|_|Error::Unavailable)?;
    authorize(&owner)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(next))
}
