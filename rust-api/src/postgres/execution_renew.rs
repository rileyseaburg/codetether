//! Renew an existing live execution lease; never acquire or resurrect one.
use super::{
    Transaction,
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

/// Validated, optional heartbeat telemetry. Identity and time are server-owned.
pub struct Progress {
    data: Object,
    log: Option<String>,
}
impl Progress {
    pub fn parse(body: &Object) -> Result<Option<Self>, Error> {
        let mut data = Object::new();
        if let Some(value) = body.get("progress_pct").filter(|v| **v != Value::Null) {
            let Value::Number(n) = value else {
                return Err(Error::Invalid);
            };
            let number = n.as_str().parse::<f64>().map_err(|_| Error::Invalid)?;
            if !number.is_finite() || !(0.0..=100.0).contains(&number) {
                return Err(Error::Invalid);
            }
            data.insert("progress_pct".into(), value.clone());
        }
        for (key, limit) in [("status_message", 4096), ("log_tail", 65536)] {
            if let Some(value) = body.get(key).filter(|v| **v != Value::Null) {
                if !matches!(value, Value::String(s) if s.len() <= limit && !s.contains('\0')) {
                    return Err(Error::Invalid);
                }
                data.insert(key.into(), value.clone());
            }
        }
        if let Some(value) = body.get("runner_metadata").filter(|v| **v != Value::Null) {
            if !matches!(value, Value::Object(_)) || json::encode(value).len() > 65536 {
                return Err(Error::Invalid);
            }
            data.insert("runner_metadata".into(), value.clone());
        }
        if data.is_empty() {
            return Ok(None);
        }
        let log = match data.remove("log_tail") {
            Some(Value::String(s)) => Some(s),
            _ => None,
        };
        Ok(Some(Self { data, log }))
    }
}
pub struct Update<'a> {
    pub checkpoint: Option<&'a Checkpoint<'a>>,
    pub progress: Option<&'a Progress>,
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
    renew_with_update(
        config,
        worker,
        task,
        run,
        seconds,
        now,
        &Update {
            checkpoint,
            progress: None,
        },
    )
}
pub fn renew_with_update(
    config: &Config,
    worker: &WorkerIdentity,
    task: &str,
    run: &str,
    seconds: u32,
    now: &Timestamp,
    update: &Update<'_>,
) -> Result<Object, Error> {
    let checkpoint = update.checkpoint;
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
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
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
    let progress = update.progress.map(|p| {
        let mut data = p.data.clone();
        data.insert("worker_id".into(), Value::String(worker.id.clone()));
        data.insert("heartbeat_at".into(), Value::String(now.clone()));
        json::encode(&Value::Object(data))
    });
    let seconds = seconds.to_string();
    let mut receipt = one(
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
            progress.as_deref(),
            update.progress.and_then(|p| p.log.as_deref()),
        ],
    )?
    .ok_or(Error::Conflict)?;
    let cancellation=one(&mut connection,"SELECT jsonb_build_object('id',c.id,'requested_at',c.requested_at,'resume_attempt',c.resume_attempt) FROM execution_cancellation_requests c JOIN task_runs r ON r.id=c.run_id WHERE c.tenant_id=$1 AND c.task_id=$2 AND c.run_id=$3 AND c.worker_id=$4 AND c.resume_attempt=COALESCE(r.resume_attempt,0) AND c.acknowledged_at IS NULL",&[Some(&worker.tenant),Some(task),Some(run),Some(&worker.id)])?;
    receipt.insert("cancellation_request".into(),cancellation.map(Value::Object).unwrap_or(Value::Null));
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body(raw: &str) -> Object {
        let Value::Object(value) = json::parse(raw).unwrap() else {
            panic!()
        };
        value
    }
    #[test]
    fn progress_accepts_bounded_fields_and_ignores_client_identity() {
        let p = Progress::parse(&body(r#"{"progress_pct":12.5,"status_message":"Building","runner_metadata":{"runner":"ci"},"log_tail":"last line","worker_id":"forged","heartbeat_at":"forged"}"#)).unwrap().unwrap();
        assert_eq!(p.data.len(), 3);
        assert_eq!(p.log.as_deref(), Some("last line"));
        assert!(!p.data.contains_key("worker_id"));
        assert!(!p.data.contains_key("heartbeat_at"));
        assert!(Progress::parse(&body(r#"{"progress_pct":null,"status_message":null,"runner_metadata":null,"log_tail":null}"#)).unwrap().is_none());
    }
    #[test]
    fn progress_rejects_invalid_types_ranges_and_sizes() {
        for raw in [
            r#"{"progress_pct":-1}"#,
            r#"{"progress_pct":100.01}"#,
            r#"{"progress_pct":"20"}"#,
            r#"{"status_message":false}"#,
            r#"{"runner_metadata":[]}"#,
            r#"{"log_tail":23}"#,
            r#"{"status_message":"a\u0000b"}"#,
        ] {
            assert!(Progress::parse(&body(raw)).is_err(), "{raw}");
        }
        for (key, size) in [("status_message", 4097), ("log_tail", 65537)] {
            assert!(
                Progress::parse(&Object::from([(
                    key.into(),
                    Value::String("x".repeat(size))
                )]))
                .is_err()
            );
        }
        let nested = Value::Object(Object::from([(
            "text".into(),
            Value::String("x".repeat(65536)),
        )]));
        assert!(Progress::parse(&Object::from([("runner_metadata".into(), nested)])).is_err());
    }
}
