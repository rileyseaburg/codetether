//! Durable Temporal signal identity. Callers project trusted task data and
//! authorize each operation; this storage layer exposes no unauthenticated route.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    ids::Uuid,
    json::{self, Object, Value},
    temporal::{self, TerminalSignal},
};
use std::net::SocketAddr;
pub struct Destination<'a> {
    pub tenant: &'a str,
    pub repository: &'a str,
    pub remote_task: u64,
    pub address: SocketAddr,
    pub namespace: &'a str,
    pub run_id: &'a str,
}
fn remote(e: temporal::Error) -> Error {
    match e {
        temporal::Error::Invalid => Error::Invalid,
        temporal::Error::Forbidden => Error::Forbidden,
        temporal::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}
fn current(c: &mut Session, d: &Destination<'_>, s: &TerminalSignal<'_>) -> Result<Object, Error> {
    let t = one(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(s.task_id), Some(d.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let Some(Value::Object(m)) = t.get("metadata") else {
        return Err(Error::Invalid);
    };
    let numeric = |key| match m.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
        Some(Value::String(v)) => v.parse().ok(),
        None | Some(Value::Null) => Some(0),
        _ => None,
    };
    let session = text(&t, "session_id")?
        .filter(|s| !s.is_empty())
        .or(text(m, "session_id")?)
        .unwrap_or("");
    if text(m, "source")? != Some("forgejo-webhook")
        || text(m, "repo")? != Some(d.repository)
        || numeric("forgejo_agent_task_id") != Some(d.remote_task)
        || m.get("temporal_orchestrated") != Some(&Value::Bool(true))
    {
        return Err(Error::Forbidden);
    }
    if text(&t, "status")? != Some(s.status)
        || text(m, "workflow_stage")? != Some(s.stage)
        || session != s.session_id
        || text(m, "pr_head_sha")?.unwrap_or("") != s.head_sha
        || numeric("pr_number") != Some(s.pull_request_number)
    {
        return Err(Error::Conflict);
    }
    let projected = temporal::projection::from_task(&t)
        .map_err(remote)?
        .ok_or(Error::Conflict)?;
    if projected.payload().map_err(remote)? != s.payload().map_err(remote)? {
        return Err(Error::Conflict);
    }
    Ok(t)
}
/// The signal is compared against a fresh database projection. The caller
/// verifies its identity plus tasks:write against each supplied current task.
/// Retries must supply the identical projection and destination. The persisted
/// request ID and pinned run ID prevent a lost receipt creating a new signal.
pub fn deliver(
    config: &Config,
    d: &Destination<'_>,
    token: &str,
    s: &TerminalSignal<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    if d.remote_task == 0
        || d.remote_task > i64::MAX as u64
        || matches!(d.run_id, "." | "..")
        || d.run_id.is_empty()
        || d.run_id.len() > 255
        || !d
            .run_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let client = temporal::Client::new(d.address, d.namespace, token).map_err(remote)?;
    let payload = s.payload().map_err(remote)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let task = current(&mut c, d, s)?;
    authorize(&task)?;
    let old = one(
        &mut c,
        "SELECT to_jsonb(j) FROM temporal_terminal_signals j WHERE tenant_id=$1 AND task_id=$2 FOR UPDATE",
        &[Some(d.tenant), Some(s.task_id)],
    )?;
    let request_id = if let Some(old) = old {
        if text(&old, "gateway")? != Some(d.address.to_string().as_str())
            || text(&old, "namespace")? != Some(d.namespace)
            || text(&old, "run_id")? != Some(d.run_id)
            || old.get("remote_task_id") != Some(&Value::from(d.remote_task))
            || old.get("payload") != Some(&payload)
        {
            return Err(Error::Conflict);
        }
        if text(&old, "state")? == Some("accepted") {
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(());
        }
        text(&old, "request_id")?
            .ok_or(Error::Unavailable)?
            .to_owned()
    } else {
        let id = Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated();
        c.query("INSERT INTO temporal_terminal_signals(tenant_id,task_id,gateway,namespace,remote_task_id,run_id,request_id,payload,state) VALUES($1,$2,$3,$4,$5::bigint,$6,$7,$8::jsonb,'pending')",&[Some(d.tenant),Some(s.task_id),Some(&d.address.to_string()),Some(d.namespace),Some(&d.remote_task.to_string()),Some(d.run_id),Some(&id),Some(&json::encode(&payload))]).map_err(|_|Error::Unavailable)?;
        id
    };
    authorize(&task)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let mut denied = None;
    let sent = client.signal_terminal_run(d.remote_task, d.run_id, &request_id, s, || {
        let result = (|| {
            let mut c = config.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let task = current(&mut c, d, s)?;
            authorize(&task)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)
        })();
        result.map_err(|e| {
            denied = Some(e);
            temporal::Error::Forbidden
        })
    });
    if let Some(e) = denied {
        return Err(e);
    }
    sent.map_err(remote)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let task = current(&mut c, d, s)?;
    authorize(&task)?;
    one(&mut c,"WITH j AS (UPDATE temporal_terminal_signals SET state='accepted',updated_at=NOW() WHERE tenant_id=$1 AND task_id=$2 AND request_id=$3 RETURNING task_id) SELECT to_jsonb(j) FROM j",&[Some(d.tenant),Some(s.task_id),Some(&request_id)])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}

/// Derive the signal from the current database task; active/non-Temporal tasks
/// are skipped. Delivery rechecks the full projection before every send.
pub fn publish(
    config: &Config,
    d: &Destination<'_>,
    task_id: &str,
    token: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2",
        &[Some(task_id), Some(d.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&task)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    let Some(signal) = temporal::projection::from_task(&task).map_err(remote)? else {
        return Ok(false);
    };
    deliver(config, d, token, &signal, &mut authorize)?;
    Ok(true)
}
