//! Durable single-attempt check publication fence. The service caller supplies
//! an authenticated workspace policy gate. No network I/O occurs under a lock.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::{
    ids::Uuid,
    json::{Object, Value},
};

/// Private reservation capability; never constructed from worker/user input.
pub struct Ticket {
    tenant: String,
    attempt: String,
}
pub enum Admission {
    Send(Ticket),
    Existing(String),
}
pub enum Outcome {
    Sent(u64),
    Rejected(u16),
    PermissionDenied,
    Unknown,
}

pub fn reserve(
    config: &Config,
    binding: &Binding<'_>,
    operation: &str,
    publication: &crate::github::check_run::Check<'_>,
    existing: Option<u64>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admission, Error> {
    let payload = publication
        .payload(binding.repository, existing)
        .map_err(|_| Error::Invalid)?;
    let payload_value = Value::Object(payload);
    let payload_json = crate::json::encode(&payload_value);
    let head = publication.head.to_ascii_lowercase();
    if operation.is_empty()
        || operation.len() > 255
        || operation.chars().any(char::is_control)
        || binding.installation == 0
        || binding.installation > i64::MAX as u64
    {
        return Err(Error::Invalid);
    }
    let attempt = Uuid::generate().map_err(|_| Error::Unavailable)?.simple();
    let installation = binding.installation.to_string();
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let existing_text = existing.map(|id| id.to_string());
    if let Some(id) = existing_text.as_deref() {
        let known = one(&mut c,"SELECT to_jsonb(p) FROM github_check_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND existing_id IS NULL AND state='sent' AND check_id=$4::bigint FOR SHARE", &[Some(binding.tenant),Some(&installation),Some(binding.repository),Some(id)])?.ok_or(Error::Conflict)?;
        if text(&known, "workspace_id")? != Some(binding.workspace)
            || text(&known, "worker")? != Some(binding.worker)
            || text(&known, "model")? != Some(binding.model)
            || text(&known, "external_id")? != Some(publication.external_id)
            || text(&known, "app_slug")? != Some(publication.app_slug)
            || text(&known, "commit_sha")? != Some(head.as_str())
            || known.get("payload").and_then(|v| {
                if let Value::Object(o) = v {
                    o.get("name")
                } else {
                    None
                }
            }) != payload_value_object_name(&payload_value)
        {
            return Err(Error::Conflict);
        }
    }
    let args = [
        Some(binding.tenant),
        Some(installation.as_str()),
        Some(binding.repository),
        Some(operation),
    ];
    one(
        &mut c,
        "WITH inserted AS (INSERT INTO github_check_publications(tenant_id,installation_id,repository,operation,workspace_id,worker,model,payload,attempt,commit_sha,external_id,app_slug,existing_id,state) VALUES($1,$2::bigint,$3,$4,$5,$6,$7,$8::jsonb,$9,$10,$11,$12,$13::bigint,'reserved') ON CONFLICT DO NOTHING RETURNING attempt) SELECT to_jsonb(inserted) FROM inserted",
        &[
            args[0],
            args[1],
            args[2],
            args[3],
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
            Some(&payload_json),
            Some(&attempt),
            Some(&head),
            Some(publication.external_id),
            Some(publication.app_slug),
            existing_text.as_deref(),
        ],
    )?;
    let row=one(&mut c,"SELECT to_jsonb(p) FROM github_check_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR UPDATE",&args)?.ok_or(Error::Conflict)?;
    if text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
        || text(&row, "commit_sha")? != Some(&head)
        || text(&row, "external_id")? != Some(publication.external_id)
        || text(&row, "app_slug")? != Some(publication.app_slug)
        || row.get("existing_id") != Some(&existing.map(Value::from).unwrap_or(Value::Null))
        || row.get("payload") != Some(&payload_value)
    {
        return Err(Error::Conflict);
    }
    let created = text(&row, "attempt")? == Some(&attempt);
    let state = text(&row, "state")?.ok_or(Error::Unavailable)?.to_owned();
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(if created {
        Admission::Send(Ticket {
            tenant: binding.tenant.into(),
            attempt,
        })
    } else {
        Admission::Existing(state)
    })
}

/// Record a confirmed remote result using the private capability returned only
/// after the reservation committed. Repeating the same result is idempotent;
/// conflicting evidence never overwrites a recorded result.
pub fn finish(config: &Config, ticket: &Ticket, outcome: Outcome) -> Result<(), Error> {
    let permission_denied = matches!(outcome, Outcome::PermissionDenied);
    let (state, id, status) = match outcome {
        Outcome::PermissionDenied => ("rejected", None, Some("403".into())),
        Outcome::Sent(id) if id > 0 && id <= i64::MAX as u64 => {
            ("sent", Some(id.to_string()), None)
        }
        Outcome::Rejected(status) if matches!(status, 400 | 401 | 403 | 404 | 409 | 422 | 429) => {
            ("rejected", None, Some(status.to_string()))
        }
        Outcome::Unknown => ("unknown", None, None),
        _ => return Err(Error::Invalid),
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let row=one(&mut c,"SELECT to_jsonb(p) FROM github_check_publications p WHERE tenant_id=$1 AND attempt=$2 FOR UPDATE",&[Some(&ticket.tenant),Some(&ticket.attempt)])?.ok_or(Error::Forbidden)?;
    let numeric = |value: Option<&str>| -> Result<Value, Error> {
        match value {
            Some(v) => crate::json::parse(v).map_err(|_| Error::Invalid),
            None => Ok(Value::Null),
        }
    };
    if state == "sent"
        && row.get("existing_id") != Some(&Value::Null)
        && row.get("existing_id") != Some(&numeric(id.as_deref())?)
    {
        return Err(Error::Conflict);
    }
    if text(&row, "state")? != Some("reserved") {
        if text(&row, "state")? != Some(state)
            || row.get("check_id") != Some(&numeric(id.as_deref())?)
            || row.get("rejection_status") != Some(&numeric(status.as_deref())?)
            || row.get("permission_denied") != Some(&Value::Bool(permission_denied))
        {
            return Err(Error::Conflict);
        }
    } else {
        one(&mut c,"WITH updated AS (UPDATE github_check_publications SET state=$3,check_id=$4::bigint,rejection_status=$5::integer,permission_denied=$6::boolean,updated_at=NOW() WHERE tenant_id=$1 AND attempt=$2 RETURNING attempt) SELECT to_jsonb(updated) FROM updated",&[Some(&ticket.tenant),Some(&ticket.attempt),Some(state),id.as_deref(),status.as_deref(),Some(if permission_denied {"true"}else{"false"})])?.ok_or(Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}

fn payload_value_object_name(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(o) => o.get("name"),
        _ => None,
    }
}
