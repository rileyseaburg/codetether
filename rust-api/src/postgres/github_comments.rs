//! Durable single-attempt comment publication fence. The service caller supplies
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
    Unknown,
}

pub fn reserve(
    config: &Config,
    binding: &Binding<'_>,
    operation: &str,
    number: u64,
    body: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admission, Error> {
    reserve_checked(
        config,
        binding,
        operation,
        number,
        body,
        None,
        &mut authorize,
    )
}
pub(super) fn reserve_checked(
    config: &Config,
    binding: &Binding<'_>,
    operation: &str,
    number: u64,
    body: &str,
    expected_status: Option<&str>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admission, Error> {
    if operation.is_empty()
        || operation.len() > 255
        || operation.chars().any(char::is_control)
        || number == 0
        || number > i64::MAX as u64
        || binding.installation == 0
        || binding.installation > i64::MAX as u64
        || body.trim().is_empty()
        || body.len() > 60_000
        || body.contains('\0')
    {
        return Err(Error::Invalid);
    }
    let attempt = Uuid::generate().map_err(|_| Error::Unavailable)?.simple();
    let installation = binding.installation.to_string();
    let number = number.to_string();
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    if let Some(status) = expected_status {
        let task = operation
            .strip_prefix("terminal:")
            .filter(|s| !s.is_empty())
            .ok_or(Error::Invalid)?;
        let row = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(task), Some(binding.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        if text(&row, "workspace_id")? != Some(binding.workspace)
            || text(&row, "status")? != Some(status)
        {
            return Err(Error::Conflict);
        }
    }
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let args = [
        Some(binding.tenant),
        Some(installation.as_str()),
        Some(binding.repository),
        Some(operation),
    ];
    one(
        &mut c,
        "WITH inserted AS (INSERT INTO github_comment_publications(tenant_id,installation_id,repository,operation,workspace_id,worker,model,issue_number,body,attempt,state) VALUES($1,$2::bigint,$3,$4,$5,$6,$7,$8::bigint,$9,$10,'reserved') ON CONFLICT(tenant_id,installation_id,repository,operation) DO NOTHING RETURNING attempt) SELECT to_jsonb(inserted) FROM inserted",
        &[
            args[0],
            args[1],
            args[2],
            args[3],
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
            Some(&number),
            Some(body),
            Some(&attempt),
        ],
    )?;
    let row=one(&mut c,"SELECT to_jsonb(p) FROM github_comment_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR UPDATE",&args)?.ok_or(Error::Unavailable)?;
    if text(&row, "workspace_id")? != Some(binding.workspace)
        || text(&row, "worker")? != Some(binding.worker)
        || text(&row, "model")? != Some(binding.model)
        || text(&row, "body")? != Some(body)
        || row.get("issue_number")
            != Some(&crate::json::parse(&number).map_err(|_| Error::Invalid)?)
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
    let (state, id, status) = match outcome {
        Outcome::Sent(id) if id > 0 && id <= i64::MAX as u64 => {
            ("sent", Some(id.to_string()), None)
        }
        Outcome::Rejected(status) if matches!(status, 400 | 401 | 403 | 404 | 410 | 422 | 429) => {
            ("rejected", None, Some(status.to_string()))
        }
        Outcome::Unknown => ("unknown", None, None),
        _ => return Err(Error::Invalid),
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let row=one(&mut c,"SELECT to_jsonb(p) FROM github_comment_publications p WHERE tenant_id=$1 AND attempt=$2 FOR UPDATE",&[Some(&ticket.tenant),Some(&ticket.attempt)])?.ok_or(Error::Forbidden)?;
    let numeric = |value: Option<&str>| -> Result<Value, Error> {
        match value {
            Some(v) => crate::json::parse(v).map_err(|_| Error::Invalid),
            None => Ok(Value::Null),
        }
    };
    if text(&row, "state")? != Some("reserved") {
        if text(&row, "state")? != Some(state)
            || row.get("comment_id") != Some(&numeric(id.as_deref())?)
            || row.get("rejection_status") != Some(&numeric(status.as_deref())?)
        {
            return Err(Error::Conflict);
        }
    } else {
        one(&mut c,"WITH updated AS (UPDATE github_comment_publications SET state=$3,comment_id=$4::bigint,rejection_status=$5::integer,updated_at=NOW() WHERE tenant_id=$1 AND attempt=$2 RETURNING attempt) SELECT to_jsonb(updated) FROM updated",&[Some(&ticket.tenant),Some(&ticket.attempt),Some(state),id.as_deref(),status.as_deref()])?.ok_or(Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
