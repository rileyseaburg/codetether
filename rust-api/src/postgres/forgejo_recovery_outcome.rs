//! Freeze a verified recovery outcome and its next-review signal atomically.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshot, Scope},
    usage::Config,
};
use crate::{
    forgejo::{owner_identity::identities, recovery_progress::Progress},
    json::{self, Object, Value},
};
/// Caller must have verified progress remotely and recheck that binding in
/// authorize. No task result string is used as evidence of a commit or CI pass.
pub fn record(
    config: &Config,
    scope: &Scope<'_>,
    task_id: &str,
    attempt: u64,
    progress: &Progress,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if attempt == 0 || attempt >= i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshot::owner(&mut c, scope)?;
    authorize(&owner)?;
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(task_id), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&task)?;
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(meta, "source")? != Some("forgejo-webhook")
        || text(meta, "workflow_stage")? != Some("review_recovery")
        || text(meta, "review_owner_id")? != Some(scope.owner)
        || text(meta, "repo")? != Some(scope.repository)
        || text(meta, "pr_head_sha")? != Some(scope.head)
        || meta.get("pr_number") != Some(&scope.number.into())
        || meta.get("recovery_review_attempt") != Some(&attempt.into())
    {
        return Err(Error::Conflict);
    }
    let status = text(&task, "status")?.ok_or(Error::Invalid)?;
    if !matches!(status, "completed" | "failed" | "cancelled") {
        return Err(Error::Conflict);
    }
    let mut next = None;
    let mut retry = false;
    let mut values = Object::from([
        ("recovery_task_id".into(), Value::String(task_id.into())),
        ("recovery_reconciled".into(), Value::Bool(true)),
    ]);
    let (state, blocker) = if status != "completed" {
        ("needs_input", Some("recovery_task_failed"))
    } else {
        match progress {
            Progress::Closed => return Err(Error::Conflict),
            Progress::Unverified { reason } => ("needs_input", Some(*reason)),
            Progress::Validation { head } => {
                if !head.eq_ignore_ascii_case(scope.head) {
                    return Err(Error::Conflict);
                }
                retry = true;
                ("validation_review", None)
            }
            Progress::NewHead { head } => {
                if head.eq_ignore_ascii_case(scope.head) {
                    return Err(Error::Conflict);
                }
                let (id, _) =
                    identities(scope.repository, scope.number, head).map_err(|_| Error::Invalid)?;
                values.insert("recovery_next_owner".into(), Value::String(id.clone()));
                values.insert("recovery_head".into(), Value::String(head.clone()));
                next = Some((id, head.as_str()));
                ("new_head_review", None)
            }
        }
    };
    values.insert("recovery_state".into(), Value::String(state.into()));
    values.insert(
        "recovery_blocker".into(),
        blocker.map_or(Value::Null, |s| Value::String(s.into())),
    );
    let outcome = Value::Object(values);
    if let Some(old) = one(
        &mut c,
        "SELECT to_jsonb(o) FROM forgejo_recovery_outcomes o WHERE tenant_id=$1 AND task_id=$2 FOR UPDATE",
        &[Some(scope.tenant), Some(task_id)],
    )? {
        if text(&old, "owner_task_id")? != Some(scope.owner)
            || old.get("attempt") != Some(&attempt.into())
            || old.get("outcome") != Some(&outcome)
        {
            return Err(Error::Conflict);
        }
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(false);
    }
    let Some(Value::Object(owner_meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if owner_meta.get("review_attempt") != Some(&attempt.into())
        || text(owner_meta, "recovery_task_id")? != Some(task_id)
        || !matches!(
            text(&owner, "status")?,
            Some("completed" | "failed" | "cancelled")
        )
    {
        return Err(Error::Conflict);
    }
    // An existing run lease can still represent a live writer even if someone
    // separately marked its task terminal.
    if one(&mut c,"SELECT jsonb_build_object('active',true) FROM task_runs WHERE tenant_id=$1 AND task_id=$2 AND status IN ('queued','running','needs_input') LIMIT 1",
        &[Some(scope.tenant),Some(task_id)])?.is_some() {return Err(Error::Conflict)}
    if (retry || next.is_some()) && text(&owner, "status")? == Some("cancelled") {
        return Err(Error::Conflict);
    }
    let next_owner = if let Some((id, head)) = next {
        let target = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(&id), Some(scope.tenant)],
        )?
        .ok_or(Error::Conflict)?;
        let Some(Value::Object(m)) = target.get("metadata") else {
            return Err(Error::Conflict);
        };
        if text(m, "source")? != Some("forgejo-review-owner")
            || m.get("review_owner") != Some(&Value::Bool(true))
            || text(m, "repo")? != Some(scope.repository)
            || m.get("pr_number") != Some(&scope.number.into())
            || text(m, "pr_head_sha")? != Some(head)
            || target.get("workspace_id") != owner.get("workspace_id")
        {
            return Err(Error::Conflict);
        }
        authorize(&target)?;
        Some(target)
    } else {
        None
    };
    if retry {
        if !super::forgejo_owner_retry::window_open(&mut c, scope)? {
            return Err(Error::Conflict);
        }
        c.query("INSERT INTO forgejo_owner_retries(tenant_id,owner_task_id,requested_epoch) VALUES($1,$2,$3::bigint) ON CONFLICT(tenant_id,owner_task_id) DO UPDATE SET requested_epoch=GREATEST(forgejo_owner_retries.requested_epoch,EXCLUDED.requested_epoch),updated_at=NOW()",
            &[Some(scope.tenant),Some(scope.owner),Some(&(attempt+1).to_string())]).map_err(|_|Error::Unavailable)?;
    }
    let encoded = json::encode(&outcome);
    c.query("INSERT INTO forgejo_recovery_outcomes(tenant_id,task_id,owner_task_id,attempt,outcome) VALUES($1,$2,$3,$4::bigint,$5::jsonb)",
        &[Some(scope.tenant),Some(task_id),Some(scope.owner),Some(&attempt.to_string()),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
    c.query("UPDATE tasks SET metadata=(metadata - ARRAY['recovery_next_owner','recovery_head']::text[]) || $4::jsonb,updated_at=NOW() WHERE tenant_id=$1 AND id IN ($2,$3)",
        &[Some(scope.tenant),Some(scope.owner),Some(task_id),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
    authorize(&owner)?;
    authorize(&task)?;
    if let Some(target) = next_owner {
        authorize(&target)?
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(true)
}
