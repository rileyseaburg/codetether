//! Serialize native issue handoffs with the existing Python inbox lock key.
//! The transaction-scoped lock survives until admission commits or rolls back.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::json::Value;
pub struct Scope<'a> {
    pub repository: &'a str,
    pub issue: u64,
    pub native_task: u64,
    pub api_base: &'a str,
    pub attempt: u64,
}
/// The callback runs inside the ownership transaction. It must not commit or
/// roll back the connection, dispatch workers, or perform external mutations.
/// authorize must verify the tenant/source binding and PR/issue pause controls;
/// a native task ID by itself conveys no tenant authorization.
pub fn run<T>(
    config: &Config,
    scope: &Scope<'_>,
    mut authorize: impl FnMut() -> Result<(), Error>,
    operation: impl FnOnce(&mut Session) -> Result<T, Error>,
) -> Result<T, Error> {
    validate(scope)?;
    authorize()?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    acquire(&mut c, scope)?;
    authorize()?;
    let result = operation(&mut c)?;
    authorize()?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}

/// Caller owns the transaction and must retain it throughout the protected
/// operation. Shared with control dispatch, which persists intent before I/O.
pub(crate) fn acquire(c: &mut Session, scope: &Scope<'_>) -> Result<(), Error> {
    validate(scope)?;
    let base = scope.api_base.trim_end_matches('/');
    let key = format!("forgejo-inbox:{base}:{}:{}", scope.repository, scope.issue);
    let lock = one(
        c,
        "SELECT jsonb_build_object('owned',pg_try_advisory_xact_lock(hashtextextended($1,0)))",
        &[Some(&key)],
    )?
    .ok_or(Error::Unavailable)?;
    if lock.get("owned") != Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    if scope.attempt > 1 {
        let newer = one(
            c,
            "WITH own AS (SELECT received_at,delivery_id FROM forgejo_webhook_inbox WHERE api_base=$1 AND native_task_id=$4::bigint ORDER BY received_at DESC,delivery_id DESC LIMIT 1) SELECT jsonb_build_object('newer',true) FROM forgejo_webhook_inbox r WHERE api_base=$1 AND context->>'repo'=$2 AND context->>'number'=$3 AND context->>'actionable'='true' AND native_task_id IS DISTINCT FROM $4::bigint AND (NOT EXISTS(SELECT 1 FROM own) OR (r.received_at,r.delivery_id)>(SELECT received_at,delivery_id FROM own)) LIMIT 1",
            &[
                Some(base),
                Some(scope.repository),
                Some(&scope.issue.to_string()),
                Some(&scope.native_task.to_string()),
            ],
        )?;
        if newer.is_some() {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

fn validate(scope: &Scope<'_>) -> Result<(), Error> {
    let base = scope.api_base.trim_end_matches('/');
    if scope.issue == 0
        || scope.issue > i64::MAX as u64
        || scope.native_task == 0
        || scope.native_task > i64::MAX as u64
        || scope.attempt == 0
        || scope.attempt > i64::MAX as u64
        || base.len() > 8192
        || !(base.starts_with("http://") || base.starts_with("https://"))
        || base.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Invalid);
    }
    crate::forgejo::owner_identity::identities(scope.repository, scope.issue, &"0".repeat(40))
        .map_err(|_| Error::Invalid)?;
    Ok(())
}
