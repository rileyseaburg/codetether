//! Resolve authorized durable receipts without retaining webhook bodies in memory.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::status_target::{self, Client, Target},
    json::{Object, Value},
};

pub(super) fn read(
    connection: &mut Session,
    binding: &Binding<'_>,
    digest: &str,
) -> Result<(Object, Object), Error> {
    let workspace = one(
        connection,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(binding.tenant), Some(binding.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    let receipt = one(connection,"SELECT to_jsonb(r) FROM forgejo_status_inbox r WHERE tenant_id=$1 AND repository=$2 AND payload_digest=$3 FOR UPDATE",
        &[Some(binding.tenant),Some(binding.repository),Some(digest)])?.ok_or(Error::Forbidden)?;
    if text(&receipt, "workspace_id")? != Some(binding.workspace)
        || text(&receipt, "worker")? != Some(binding.worker)
        || text(&receipt, "model")? != Some(binding.model)
    {
        return Err(Error::Conflict);
    }
    Ok((receipt, workspace))
}
pub(super) fn begin(config: &Config) -> Result<Session, Error> {
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    connection
        .query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    Ok(connection)
}
pub(super) fn snapshot(
    config: &Config,
    binding: &Binding<'_>,
    digest: &str,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Object, Error> {
    let mut connection = begin(config)?;
    let (receipt, workspace) = read(&mut connection, binding, digest)?;
    authorize(&workspace)?;
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    Ok(receipt)
}
fn remote_error(error: Error) -> status_target::Error {
    match error {
        Error::Forbidden => status_target::Error::Forbidden,
        Error::Invalid => status_target::Error::Invalid,
        Error::Conflict => status_target::Error::Changed,
        _ => status_target::Error::Unavailable,
    }
}
fn storage_error(error: status_target::Error) -> Error {
    match error {
        status_target::Error::Forbidden => Error::Forbidden,
        status_target::Error::Invalid => Error::Invalid,
        status_target::Error::Ambiguous | status_target::Error::Changed => Error::Conflict,
        _ => Error::Unavailable,
    }
}
/// Re-resolve a persisted status against the current PR and commit its target.
/// Authorization is refreshed around every remote read and before commit. The
/// explicit enable flag and configured binding are supplied by the caller.
/// No match leaves the receipt pending. A changed prior resolution is a conflict;
/// no task is dispatched and no stored execution destination is overwritten.
pub fn resolve(
    config: &Config,
    binding: &Binding<'_>,
    digest: &str,
    enabled: bool,
    client: &Client,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Target>, Error> {
    if !enabled {
        return Err(Error::Forbidden);
    }
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    let saved = snapshot(config, binding, digest, &mut authorize)?;
    let Some(Value::Object(intent)) = saved.get("intent") else {
        return Err(Error::Invalid);
    };
    let head = text(intent, "head_sha")?.ok_or(Error::Invalid)?;
    let target = client
        .resolve_head(binding.repository, head, || {
            let current =
                snapshot(config, binding, digest, &mut authorize).map_err(remote_error)?;
            if current != saved {
                return Err(status_target::Error::Changed);
            }
            Ok(())
        })
        .map_err(storage_error)?;
    let Some(target) = target else {
        return Ok(None);
    };
    if super::forgejo_recovery_runtime::paused(binding.repository, target.number) {
        return Err(Error::Conflict);
    }
    let mut connection = begin(config)?;
    let (current, workspace) = read(&mut connection, binding, digest)?;
    if current != saved {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    let number = target.number.to_string();
    connection.query("INSERT INTO forgejo_status_resolution(tenant_id,repository,payload_digest,pull_request_number,head_sha,branch) VALUES($1,$2,$3,$4::bigint,$5,$6) ON CONFLICT DO NOTHING",
        &[Some(binding.tenant),Some(binding.repository),Some(digest),Some(&number),Some(&target.head),Some(&target.branch)]).map_err(|_|Error::Unavailable)?;
    let stored=one(&mut connection,"SELECT to_jsonb(r) FROM forgejo_status_resolution r WHERE tenant_id=$1 AND repository=$2 AND payload_digest=$3 FOR UPDATE",
        &[Some(binding.tenant),Some(binding.repository),Some(digest)])?.ok_or(Error::Unavailable)?;
    if stored.get("pull_request_number") != Some(&target.number.into())
        || text(&stored, "head_sha")? != Some(target.head.as_str())
        || text(&stored, "branch")? != Some(target.branch.as_str())
    {
        return Err(Error::Conflict);
    }
    if super::forgejo_recovery_runtime::paused(binding.repository, target.number) {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(target))
}
