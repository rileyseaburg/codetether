//! Stop a repair task and revoke its execution lease in one transaction.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_review_snapshot::{self as snapshot, Scope},
    usage::Config,
};
use crate::{
    execution::AgentTask,
    json::{Object, Value},
    timestamp::Timestamp,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NativeRequestCancelled,
    PullRequestClosed,
    AutomationPaused,
}
impl Reason {
    fn code(self) -> &'static str {
        match self {
            Self::NativeRequestCancelled => "native_request_cancelled",
            Self::PullRequestClosed => "pull_request_closed",
            Self::AutomationPaused => "automation_paused",
        }
    }
}
/// The caller verifies the stop condition and current access in authorize.
/// Returning an already-cancelled task permits retrying failed notifications.
pub fn cancel(
    config: &Config,
    scope: &Scope<'_>,
    task_id: &str,
    attempt: u64,
    reason: Reason,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<AgentTask>, Error> {
    if attempt == 0 || attempt >= i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshot::owner(&mut c, scope)?;
    authorize(&owner)?;
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
        &[Some(scope.tenant), Some(task_id)],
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
    let journal=one(&mut c,
        "SELECT to_jsonb(a) FROM forgejo_review_admissions a WHERE tenant_id=$1 AND parent_task_id=$2 AND task_id=$3 AND work_key=$4 FOR SHARE",
        &[Some(scope.tenant),Some(scope.owner),Some(task_id),Some(&format!("forgejo-review-recovery:{}:{attempt}",scope.owner))])?.ok_or(Error::Conflict)?;
    let run = text(&journal, "run_id")?.ok_or(Error::Invalid)?;
    let runs = rows(
        &mut c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND (id=$2 OR status IN ('queued','running','needs_input')) ORDER BY id LIMIT 3 FOR UPDATE",
        &[Some(task_id), Some(run)],
    )?;
    if runs.len() != 1
        || text(&runs[0], "id")? != Some(run)
        || text(&runs[0], "tenant_id")? != Some(scope.tenant)
    {
        return Err(Error::Conflict);
    }
    let active = matches!(
        text(&runs[0], "status")?,
        Some("queued" | "running" | "needs_input")
    );
    if matches!(text(&task, "status")?, Some("completed" | "failed")) {
        if active {
            return Err(Error::Conflict);
        }
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(None);
    }
    if !matches!(
        text(&task, "status")?,
        Some(
            "pending" | "queued" | "assigned" | "running" | "working" | "in_progress" | "cancelled"
        )
    ) {
        return Err(Error::Conflict);
    }
    let date = now.isoformat();
    c.query("UPDATE task_runs SET status='cancelled',completed_at=$3::timestamptz,updated_at=$3::timestamptz,lease_owner=NULL,lease_expires_at=NULL WHERE tenant_id=$1 AND id=$2 AND status IN ('queued','running','needs_input')",
        &[Some(scope.tenant),Some(run),Some(&date)]).map_err(|_|Error::Unavailable)?;
    let updated = if text(&task, "status")? == Some("cancelled") {
        task.clone()
    } else {
        one(&mut c,"WITH t AS (UPDATE tasks SET status='cancelled',error=$4,completed_at=COALESCE(completed_at,$3::timestamptz),updated_at=$3::timestamptz,metadata=metadata || jsonb_build_object('recovery_cancel_reason',$4::text) WHERE tenant_id=$1 AND id=$2 RETURNING *) SELECT to_jsonb(t) FROM t",
            &[Some(scope.tenant),Some(task_id),Some(&date),Some(reason.code())])?.ok_or(Error::Conflict)?
    };
    super::decision_audit::settle_task(&mut c, scope.tenant, task_id)?;
    authorize(&owner)?;
    authorize(&updated)?;
    let notification = AgentTask::from_row(&updated, now).map_err(|_| Error::Invalid)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(notification))
}
