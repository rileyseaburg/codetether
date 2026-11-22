//! Renew an existing live execution lease; never acquire or resurrect one.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    json::{self, Object, Value},
    timestamp::Timestamp,
};

pub struct Checkpoint<'a> {
    pub sequence: i32,
    pub data: &'a Object,
}

pub fn renew(
    config: &Config,
    worker: &WorkerIdentity,
    task: &str,
    run: &str,
    seconds: u32,
    now: &Timestamp,
) -> Result<Object, Error> {
    renew_with_checkpoint(config, worker, task, run, seconds, now, None)
}

pub fn renew_with_checkpoint(
    config: &Config,
    worker: &WorkerIdentity,
    task: &str,
    run: &str,
    seconds: u32,
    now: &Timestamp,
    checkpoint: Option<&Checkpoint<'_>>,
) -> Result<Object, Error> {
    if worker.id.is_empty()
        || worker.tenant.is_empty()
        || task.is_empty()
        || run.is_empty()
        || task.len() > 1024
        || run.len() > 1024
        || !(1..=3600).contains(&seconds)
    {
        return Err(Error::Invalid);
    }
    let data = if let Some(checkpoint) = checkpoint {
        let encoded = json::encode(&Value::Object(checkpoint.data.clone()));
        if checkpoint.sequence <= 0 || encoded.len() > 512 * 1024 {
            return Err(Error::Invalid);
        }
        Some(encoded)
    } else {
        None
    };
    let sequence = checkpoint.map(|checkpoint| checkpoint.sequence.to_string());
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
    let owned = one(
        &mut connection,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(task), Some(&worker.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    if text(&owned, "worker_id")? != Some(worker.id.as_str()) {
        return Err(Error::Forbidden);
    }
    if text(&owned, "status")? != Some("running") {
        return Err(Error::Conflict);
    }
    let now = now.isoformat();
    let seconds = seconds.to_string();
    let receipt = one(
        &mut connection,
        include_str!("../../sql/renew_execution_run.sql"),
        &[
            Some(run),
            Some(task),
            Some(&worker.tenant),
            Some(&worker.id),
            Some(&now),
            Some(&seconds),
            sequence.as_deref(),
            data.as_deref(),
        ],
    )?
    .ok_or(Error::Conflict)?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(receipt)
}
