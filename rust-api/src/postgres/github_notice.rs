//! Consume an intake notice only after its exact publication has been confirmed.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    usage::Config,
};
use crate::json::{Object, Value};
pub(super) fn operation(digest: &str) -> String {
    format!("inbox:{digest}")
}
pub(super) fn settle(
    config: &Config,
    binding: &Binding<'_>,
    digest: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::Invalid);
    }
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
    let install = binding.installation.to_string();
    let args = [
        Some(binding.tenant),
        Some(install.as_str()),
        Some(binding.repository),
        Some(digest),
    ];
    let inbox=one(&mut c,"SELECT to_jsonb(i) FROM github_mention_inbox i WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND payload_digest=$4 FOR UPDATE",&args)?.ok_or(Error::Forbidden)?;
    for (key, expected) in [
        ("workspace_id", binding.workspace),
        ("worker", binding.worker),
        ("model", binding.model),
    ] {
        if text(&inbox, key)? != Some(expected) {
            return Err(Error::Conflict);
        }
    }
    let publication = one(
        &mut c,
        "SELECT to_jsonb(p) FROM github_comment_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR SHARE",
        &[args[0], args[1], args[2], Some(&operation(digest))],
    )?;
    let Some(publication) = publication else {
        authorize(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(false);
    };
    for key in ["workspace_id", "worker", "model"] {
        if publication.get(key) != inbox.get(key) {
            return Err(Error::Conflict);
        }
    }
    let Some(Value::Object(context)) = inbox.get("context") else {
        return Err(Error::Invalid);
    };
    if publication.get("issue_number") != context.get("issue_number")
        || inbox.get("task_id") != Some(&Value::Null)
    {
        return Err(Error::Conflict);
    }
    if text(&publication, "state")? != Some("sent") {
        return Err(Error::OutcomeUnknown);
    }
    one(&mut c,"WITH updated AS (UPDATE github_mention_inbox SET consumed_at=COALESCE(consumed_at,NOW()) WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND payload_digest=$4 RETURNING payload_digest) SELECT to_jsonb(updated) FROM updated",&args)?.ok_or(Error::Unavailable)?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(true)
}
