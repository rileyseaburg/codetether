//! Cancel legacy workflow work without mistaking a request for worker termination.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub workspace: &'a str,
    pub repository: &'a str,
    pub issue: u64,
    pub api_base: &'a str,
    pub task: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Cancelled,
    AlreadyTerminal,
    Requested,
}
/// Caller authorizes both the workspace and task; checks are repeated before commit.
pub fn cancel(
    config: &Config,
    scope: &Scope<'_>,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object, &Object) -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if scope.issue == 0
        || scope.issue > i64::MAX as u64
        || [scope.tenant, scope.workspace, scope.task, scope.api_base]
            .iter()
            .any(|v| v.is_empty() || v.len() > 8192 || v.chars().any(char::is_control))
        || matches!(scope.workspace, "global" | "__pending__")
    {
        return Err(Error::Invalid);
    }
    crate::forgejo::owner_identity::identities(scope.repository, scope.issue, &"0".repeat(40))
        .map_err(|_| Error::Invalid)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.batch("SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='5s'")
        .map_err(|_| Error::Unavailable)?;
    let lock = format!(
        "forgejo-inbox:{}:{}:{}",
        scope.api_base, scope.repository, scope.issue
    );
    let locked = one(
        &mut c,
        "SELECT jsonb_build_object('owned',pg_try_advisory_xact_lock(hashtextextended($1,0)))",
        &[Some(&lock)],
    )?
    .ok_or(Error::Unavailable)?;
    if locked.get("owned") != Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(scope.workspace), Some(scope.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let task=one(&mut c,"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR UPDATE",&[Some(scope.task),Some(scope.tenant),Some(scope.workspace)])?.ok_or(Error::Forbidden)?;
    authorize(&workspace, &task)?;
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Invalid);
    };
    let number = match meta.get("issue_number") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
        _ => None,
    };
    if text(meta, "source")? != Some("forgejo-webhook")
        || meta.get("temporal_orchestrated") != Some(&Value::Bool(true))
        || text(meta, "repo")? != Some(scope.repository)
        || number != Some(scope.issue)
        || text(meta, "forgejo_api_url")? != Some(scope.api_base)
    {
        return Err(Error::Forbidden);
    }
    let transferred=one(&mut c,"SELECT jsonb_build_object('exists',EXISTS(SELECT 1 FROM forgejo_legacy_transfers t JOIN forgejo_webhook_inbox r USING(delivery_id) WHERE r.api_base=$1 AND r.context->>'repo'=$2 AND r.context->>'number'=$3))",&[Some(scope.api_base),Some(scope.repository),Some(&scope.issue.to_string())])?.ok_or(Error::Unavailable)?;
    if transferred.get("exists") == Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    let active = rows(
        &mut c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status NOT IN ('completed','failed','cancelled') ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(scope.task)],
    )?;
    if active.len() > 1
        || active
            .iter()
            .any(|r| text(r, "tenant_id").ok().flatten() != Some(scope.tenant))
    {
        return Err(Error::Conflict);
    }
    let state = text(&task, "status")?.ok_or(Error::Invalid)?;
    let outcome = if matches!(state, "completed" | "failed" | "cancelled") {
        if !active.is_empty() {
            return Err(Error::Conflict);
        }
        Outcome::AlreadyTerminal
    } else if state == "running" {
        let run = active.first().ok_or(Error::Conflict)?;
        if text(run, "status")? != Some("running")
            || text(run, "lease_owner")?.is_none_or(str::is_empty)
        {
            return Err(Error::Conflict);
        }
        super::execution_cancellation::request_on(&mut c, &task, run)?;
        Outcome::Requested
    } else if matches!(state, "pending" | "queued") {
        if text(&task, "worker_id")?.is_some_and(|s| !s.is_empty())
            || active.iter().any(|r| {
                text(r, "status").ok().flatten() != Some("queued")
                    || text(r, "lease_owner").ok().flatten().is_some()
            })
        {
            return Err(Error::Conflict);
        }
        let date = now.isoformat();
        c.query("UPDATE task_runs SET status='cancelled',completed_at=$2::timestamptz,updated_at=$2::timestamptz,lease_expires_at=NULL WHERE task_id=$1 AND status='queued'",&[Some(scope.task),Some(&date)]).map_err(|_|Error::Unavailable)?;
        c.query("UPDATE tasks SET status='cancelled',completed_at=$2::timestamptz,updated_at=$2::timestamptz WHERE id=$1",&[Some(scope.task),Some(&date)]).map_err(|_|Error::Unavailable)?;
        super::decision_audit::settle_task(&mut c, scope.tenant, scope.task)?;
        Outcome::Cancelled
    } else {
        return Err(Error::Conflict);
    };
    authorize(&workspace, &task)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(outcome)
}
