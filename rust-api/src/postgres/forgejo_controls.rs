//! Durable signed control admission and ownership-fenced Temporal dispatch.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    temporal_signals::Destination,
    usage::Config,
};
use crate::{
    forgejo::control::Control,
    ids::Uuid,
    json::{self, Object, Value},
    temporal,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub temporal_request_id: String,
    pub accepted: bool,
}

/// Resolve the task and destination from trusted configuration before admission.
/// The callback must verify current tenant identity and task authorization.
/// A receipt proves durable admission only, not retry ownership or dispatch.
pub fn admit(
    config: &Config,
    destination: &Destination<'_>,
    task_id: &str,
    control: &Control,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Receipt, Error> {
    let d = destination;
    if d.tenant.is_empty()
        || task_id.is_empty()
        || control.task() != d.remote_task
        || d.run_id.is_empty()
        || d.run_id.len() > 255
        || matches!(d.run_id, "." | "..")
        || !d
            .run_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    temporal::Client::new(d.address, d.namespace, "validation-only").map_err(|_| Error::Invalid)?;
    let payload = control
        .signal()
        .payload(control.task(), control.request_id())
        .map_err(|_| Error::Invalid)?;
    let intent = Value::Object(Object::from([
        ("repository".into(), Value::String(d.repository.into())),
        ("gateway".into(), Value::String(d.address.to_string())),
        ("namespace".into(), Value::String(d.namespace.into())),
        ("run_id".into(), Value::String(d.run_id.into())),
        ("digest".into(), Value::String(control.digest().into())),
        ("payload".into(), payload),
    ]));
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // Serialize even competing requests that name different tasks. Length-prefix
    // the tenant so separators in names cannot alias another request's lock key.
    let key = format!(
        "forgejo-control:{}:{}:{}",
        d.tenant.len(),
        d.tenant,
        control.request_id()
    );
    let lock = one(
        &mut c,
        "SELECT jsonb_build_object('owned',pg_try_advisory_xact_lock(hashtextextended($1,0)))",
        &[Some(&key)],
    )?
    .ok_or(Error::Unavailable)?;
    if lock.get("owned") != Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    let task = current(&mut c, d, task_id)?;
    authorize(&task)?;
    let old = one(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_control_requests r WHERE tenant_id=$1 AND request_id=$2 FOR UPDATE",
        &[Some(d.tenant), Some(control.request_id())],
    )?;
    let receipt = if let Some(old) = old {
        if text(&old, "task_id")? != Some(task_id) || old.get("intent") != Some(&intent) {
            return Err(Error::Conflict);
        }
        Receipt {
            temporal_request_id: text(&old, "temporal_request_id")?
                .ok_or(Error::Unavailable)?
                .into(),
            accepted: text(&old, "state")? == Some("accepted"),
        }
    } else {
        let id = Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated();
        c.query("INSERT INTO forgejo_control_requests(tenant_id,request_id,task_id,intent,temporal_request_id) VALUES($1,$2,$3,$4::jsonb,$5)", &[Some(d.tenant), Some(control.request_id()), Some(task_id), Some(&json::encode(&intent)), Some(&id)]).map_err(|_| Error::Unavailable)?;
        Receipt {
            temporal_request_id: id,
            accepted: false,
        }
    };
    authorize(&task)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(receipt)
}

fn current(c: &mut super::Session, d: &Destination<'_>, task_id: &str) -> Result<Object, Error> {
    let task = one(
        c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        &[Some(task_id), Some(d.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let Some(Value::Object(metadata)) = task.get("metadata") else {
        return Err(Error::Forbidden);
    };
    let remote = match metadata.get("forgejo_agent_task_id") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
        Some(Value::String(s)) => s.parse::<u64>().ok(),
        _ => None,
    };
    if text(metadata, "source")? != Some("forgejo-webhook")
        || text(metadata, "repo")? != Some(d.repository)
        || remote != Some(d.remote_task)
        || metadata.get("temporal_orchestrated") != Some(&Value::Bool(true))
    {
        return Err(Error::Forbidden);
    }
    Ok(task)
}

/// Send a durably admitted control under the same issue lock used by inbox
/// writers. Unknown receipts leave the persisted UUID pending for exact retry.
/// The callback must check current identity, task permission and pause controls.
pub fn deliver(
    config: &Config,
    destination: &Destination<'_>,
    task_id: &str,
    control: &Control,
    token: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let d = destination;
    let client =
        temporal::Client::new(d.address, d.namespace, token).map_err(|_| Error::Invalid)?;
    let receipt = admit(config, d, task_id, control, &mut authorize)?;
    if receipt.accepted {
        return Ok(());
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    // Resolve scope from durable intake, never from the signed control payload.
    // Legacy tasks without intake evidence cannot be retried through this path.
    let intake = one(&mut c,
        "SELECT jsonb_build_object('base',api_base,'issue',context->>'number') FROM forgejo_webhook_inbox WHERE native_task_id=$1::bigint AND context->>'repo'=$2 ORDER BY received_at DESC,delivery_id DESC LIMIT 1",
        &[Some(&d.remote_task.to_string()),Some(d.repository)])?.ok_or(Error::Conflict)?;
    let base = text(&intake, "base")?.ok_or(Error::Conflict)?;
    let issue = text(&intake, "issue")?
        .ok_or(Error::Conflict)?
        .parse::<u64>()
        .map_err(|_| Error::Conflict)?;
    let check_pause = || {
        if matches!(control.signal().action, temporal::ControlAction::Retry)
            && super::forgejo_recovery_runtime::paused(d.repository, issue)
        {
            Err(Error::Forbidden)
        } else {
            Ok(())
        }
    };
    check_pause()?;
    super::forgejo_execution_ownership::acquire(
        &mut c,
        &super::forgejo_execution_ownership::Scope {
            repository: d.repository,
            issue,
            native_task: d.remote_task,
            api_base: base,
            attempt: if matches!(control.signal().action, temporal::ControlAction::Retry) {
                2
            } else {
                1
            },
        },
    )?;
    let task = current(&mut c, d, task_id)?;
    authorize(&task)?;
    let stored = one(&mut c,"SELECT to_jsonb(r) FROM forgejo_control_requests r WHERE tenant_id=$1 AND request_id=$2 FOR UPDATE", &[Some(d.tenant),Some(control.request_id())])?.ok_or(Error::Conflict)?;
    if text(&stored, "temporal_request_id")? != Some(&receipt.temporal_request_id) {
        return Err(Error::Conflict);
    }
    // Another dispatcher may have completed between admission and locking.
    if text(&stored, "state")? != Some("accepted") {
        let mut denied = None;
        let result = client.signal_control_run(
            d.remote_task,
            d.run_id,
            &receipt.temporal_request_id,
            &control.signal(),
            || {
                check_pause().and_then(|()| authorize(&task)).map_err(|e| {
                    denied = Some(e);
                    temporal::Error::Forbidden
                })
            },
        );
        if let Some(error) = denied {
            return Err(error);
        }
        result.map_err(|e| match e {
            temporal::Error::Invalid => Error::Invalid,
            temporal::Error::Forbidden => Error::Forbidden,
            temporal::Error::OutcomeUnknown => Error::OutcomeUnknown,
        })?;
        // A failed post-send check rolls back the receipt, not the external
        // signal. The pending UUID ensures a future retry remains deduplicated.
        authorize(&task)?;
        c.query("UPDATE forgejo_control_requests SET state='accepted',updated_at=NOW() WHERE tenant_id=$1 AND request_id=$2 AND temporal_request_id=$3", &[Some(d.tenant),Some(control.request_id()),Some(&receipt.temporal_request_id)]).map_err(|_|Error::OutcomeUnknown)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
