//! Durable signed control admission. No external signal is sent by this module.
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
    let task = one(
        &mut c,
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
