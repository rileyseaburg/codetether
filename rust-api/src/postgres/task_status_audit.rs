//! Tenant-scoped status history. Migration 173 records changes atomically.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows},
    usage::Config,
};
use crate::json::Object;

/// Read newest transitions for one run after authorizing its owning task.
/// Both task and run must belong to `tenant`. The caller supplies a fresh
/// authorization check, which is repeated before returning the snapshot.
/// Shared row locks keep the task/run ownership fixed during authorization.
/// Limits outside 1..=200 and malformed identifiers are rejected.
pub fn history(
    config: &Config,
    tenant: &str,
    run: &str,
    limit: u32,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Vec<Object>, Error> {
    if !(1..=200).contains(&limit)
        || [tenant, run]
            .iter()
            .any(|v| v.is_empty() || v.len() > 1024 || v.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    connection
        .batch("SET LOCAL statement_timeout='5s'; SET LOCAL lock_timeout='5s'")
        .map_err(|_| Error::Unavailable)?;
    let task = one(&mut connection,
        "SELECT to_jsonb(t) FROM tasks t JOIN task_runs r ON r.task_id=t.id WHERE r.id=$1 AND r.tenant_id=$2 AND t.tenant_id=$2 FOR SHARE OF t,r",
        &[Some(run), Some(tenant)])?.ok_or(Error::Forbidden)?;
    authorize(&task)?;
    let result = rows(
        &mut connection,
        "SELECT jsonb_build_object('task_run_id',task_run_id,'old_status',old_status,'new_status',new_status,'actor',actor,'reason',reason,'metadata',transition_metadata,'created_at',created_at) FROM task_status_audit WHERE task_run_id=$1 ORDER BY created_at DESC,id DESC LIMIT $2::integer",
        &[Some(run), Some(&limit.to_string())],
    )?;
    authorize(&task)?;
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    Ok(result)
}
