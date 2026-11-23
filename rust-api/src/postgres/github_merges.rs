//! Durable merge fence. Only a newly committed reservation grants a send
//! capability. No timeout or operation-key change permits a second attempt.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::{github::merge::Merge, ids::Uuid, json::Object};

pub struct Ticket {
    tenant: String,
    attempt: String,
}
pub enum Admission {
    Send(Ticket),
    Existing(String),
}
pub enum Outcome {
    Merged(String),
    Rejected(u16),
    Unknown,
}

pub fn reserve(
    config: &Config,
    binding: &Binding<'_>,
    operation: &str,
    merge: &Merge<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Admission, Error> {
    if operation.is_empty()
        || operation.len() > 255
        || operation.chars().any(char::is_control)
        || merge.number == 0
        || merge.number > i64::MAX as u64
        || binding.installation == 0
        || binding.installation > i64::MAX as u64
        || !sha(merge.head)
        || merge.title.len() > 1024
        || merge.message.len() > 60000
        || merge.title.contains(['\0', '\r', '\n'])
        || merge.message.contains('\0')
    {
        return Err(Error::Invalid);
    }
    let head = merge.head.to_ascii_lowercase();
    let attempt = Uuid::generate().map_err(|_| Error::Unavailable)?.simple();
    let installation = binding.installation.to_string();
    let number = merge.number.to_string();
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
    let args = [
        Some(binding.tenant),
        Some(installation.as_str()),
        Some(binding.repository),
        Some(operation),
    ];
    one(
        &mut c,
        "WITH inserted AS (INSERT INTO github_merge_intents(tenant_id,installation_id,repository,operation,workspace_id,worker,model,pr_number,head_sha,method,title,message,attempt,state) VALUES($1,$2::bigint,$3,$4,$5,$6,$7,$8::bigint,$9,$10,$11,$12,$13,'reserved') ON CONFLICT DO NOTHING RETURNING attempt) SELECT to_jsonb(inserted) FROM inserted",
        &[
            args[0],
            args[1],
            args[2],
            args[3],
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
            Some(&number),
            Some(&head),
            Some(merge.method.as_str()),
            Some(merge.title),
            Some(merge.message),
            Some(&attempt),
        ],
    )?;
    // A competing key for the same PR is a conflict, never a new capability.
    let row = one(&mut c,"SELECT to_jsonb(p) FROM github_merge_intents p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR UPDATE", &args)?.ok_or(Error::Conflict)?;
    for (key, expected) in [
        ("workspace_id", binding.workspace),
        ("worker", binding.worker),
        ("model", binding.model),
        ("head_sha", head.as_str()),
        ("method", merge.method.as_str()),
        ("title", merge.title),
        ("message", merge.message),
    ] {
        if text(&row, key)? != Some(expected) {
            return Err(Error::Conflict);
        }
    }
    if row.get("pr_number") != Some(&crate::json::Value::from(merge.number)) {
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

/// Persist remote evidence even if sender authorization has since been revoked.
/// The private ticket proves ownership of the sole committed send attempt.
pub fn finish(config: &Config, ticket: &Ticket, outcome: Outcome) -> Result<(), Error> {
    let (state, commit, status) = match outcome {
        Outcome::Merged(commit) if sha(&commit) => {
            ("merged", Some(commit.to_ascii_lowercase()), None)
        }
        Outcome::Rejected(status)
            if matches!(status, 400 | 401 | 403 | 404 | 405 | 409 | 422 | 429) =>
        {
            ("rejected", None, Some(status.to_string()))
        }
        Outcome::Unknown => ("unknown", None, None),
        _ => return Err(Error::Invalid),
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let row = one(&mut c,"SELECT to_jsonb(p) FROM github_merge_intents p WHERE tenant_id=$1 AND attempt=$2 FOR UPDATE", &[Some(&ticket.tenant),Some(&ticket.attempt)])?.ok_or(Error::Forbidden)?;
    if text(&row, "state")? != Some("reserved") {
        let expected_status = match &status {
            Some(s) => crate::json::parse(s).map_err(|_| Error::Invalid)?,
            None => crate::json::Value::Null,
        };
        if text(&row, "state")? != Some(state)
            || text(&row, "merge_sha")? != commit.as_deref()
            || row.get("rejection_status") != Some(&expected_status)
        {
            return Err(Error::Conflict);
        }
    } else {
        one(&mut c,"WITH updated AS (UPDATE github_merge_intents SET state=$3,merge_sha=$4,rejection_status=$5::integer,updated_at=NOW() WHERE tenant_id=$1 AND attempt=$2 RETURNING attempt) SELECT to_jsonb(updated) FROM updated",
            &[Some(&ticket.tenant),Some(&ticket.attempt),Some(state),commit.as_deref(),status.as_deref()])?.ok_or(Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
fn sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
