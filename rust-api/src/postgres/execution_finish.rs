//! Terminal task/run updates fenced by the current worker lease.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{conversations::worker_sync::WorkerIdentity, json::Object, timestamp::Timestamp};

pub struct Completion<'a> {
    pub task: &'a str,
    pub run: &'a str,
    pub status: &'a str,
    pub result: Option<&'a str>,
    pub error: Option<&'a str>,
}

/// No publication occurs here. Callers may publish only the confirmed receipt.
/// A repeated completion conflicts; an uncertain commit must be reconciled by read.
pub fn finish(
    config: &Config,
    worker: &WorkerIdentity,
    completion: &Completion<'_>,
    now: &Timestamp,
) -> Result<Object, Error> {
    if completion.task.is_empty()
        || completion.run.is_empty()
        || completion.task.len() > 1024
        || completion.run.len() > 1024
        || worker.id.is_empty()
        || worker.tenant.is_empty()
        || !matches!(completion.status, "completed" | "failed" | "cancelled")
        || completion.result.is_some_and(|v| v.len() > 1024 * 1024)
        || completion.error.is_some_and(|v| v.len() > 65536)
    {
        return Err(Error::Invalid);
    }
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let registered = one(
        &mut connection,
        "SELECT to_jsonb(w) FROM workers w WHERE worker_id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(&worker.id), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if text(&registered, "status")? != Some("active") {
        return Err(Error::Forbidden);
    }
    let task = one(
        &mut connection,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(completion.task), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if text(&task, "worker_id")? != Some(worker.id.as_str()) {
        return Err(Error::Forbidden);
    }
    if text(&task, "status")? != Some("running") {
        return Err(Error::Conflict);
    }
    let now = now.isoformat();
    let receipt = one(
        &mut connection,
        include_str!("../../sql/finish_execution_run.sql"),
        &[
            Some(completion.run),
            Some(completion.task),
            Some(&worker.tenant),
            Some(&worker.id),
            Some(&now),
            Some(completion.status),
            completion.result,
            completion.error,
        ],
    )?
    .ok_or(Error::Conflict)?;
    let updated = connection.query("UPDATE tasks SET status=$3,result=$4,error=$5,completed_at=$6::timestamptz,updated_at=$6::timestamptz WHERE id=$1 AND tenant_id=$2", &[
        Some(completion.task), Some(&worker.tenant), Some(completion.status), completion.result, completion.error, Some(&now),
    ]).map_err(|_| Error::Unavailable)?;
    if updated.command != "UPDATE 1" || updated.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(receipt)
}
