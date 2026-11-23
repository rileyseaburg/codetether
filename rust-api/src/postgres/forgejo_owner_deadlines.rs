//! Persist the legacy-drain and execution budgets across progression restarts.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Deadline {
    Open,
    DrainExpired,
    ExecutionExpired,
}
pub fn touch(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    ready: bool,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Deadline, Error> {
    if attempt == 0 || attempt > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(m)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if !matches!(
        text(&owner, "status")?,
        Some("working" | "pending" | "running")
    ) || match m.get("review_attempt") {
        Some(v) => v != &attempt.into(),
        None => attempt != 1,
    } {
        return Err(Error::Conflict);
    }
    let attempt = attempt.to_string();
    let date = now.isoformat();
    let args = [
        Some(scope.tenant),
        Some(scope.owner),
        Some(attempt.as_str()),
        Some(date.as_str()),
    ];
    c.query("INSERT INTO forgejo_owner_deadlines(tenant_id,owner_task_id,attempt,started_at) VALUES($1,$2,$3::bigint,$4::timestamptz) ON CONFLICT DO NOTHING",&args).map_err(|_|Error::Unavailable)?;
    let state=one(&mut c,"SELECT jsonb_build_object('drain_expired',execution_started_at IS NULL AND started_at+INTERVAL '30 minutes'<=$4::timestamptz,'execution_expired',execution_started_at IS NOT NULL AND execution_started_at+INTERVAL '3 hours'<=$4::timestamptz) FROM forgejo_owner_deadlines WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint FOR UPDATE",&args)?.ok_or(Error::Conflict)?;
    let result = if state.get("drain_expired") == Some(&Value::Bool(true)) {
        Deadline::DrainExpired
    } else if state.get("execution_expired") == Some(&Value::Bool(true)) {
        Deadline::ExecutionExpired
    } else {
        Deadline::Open
    };
    if ready && result == Deadline::Open {
        c.query("UPDATE forgejo_owner_deadlines SET execution_started_at=COALESCE(execution_started_at,$4::timestamptz) WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint",&args).map_err(|_|Error::Unavailable)?;
    }
    authorize(&owner)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
