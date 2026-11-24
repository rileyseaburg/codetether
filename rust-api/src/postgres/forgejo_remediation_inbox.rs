//! Durable unverified remediation requests; this module never dispatches work.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::remediation::Request,
    json::{self, Object, Value},
};

/// The callback must revalidate service identity and workspace automation grants.
/// Acceptance persists claims only; it does not verify the author or session.
pub fn accept(
    config: &Config,
    b: &Binding<'_>,
    request: &Request,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if [b.tenant, b.workspace, b.worker, b.model]
        .iter()
        .any(|v| v.is_empty() || v.len() > 255 || v.chars().any(char::is_control))
        || b.workspace == "global"
    {
        return Err(Error::Invalid);
    }
    if request.repository() != b.repository
        || request.claimed_metadata().get("target_agent_name")
            != Some(&Value::String(b.worker.into()))
    {
        return Err(Error::Forbidden);
    }
    // Do not admit an intent that the current local transport cannot deliver.
    if json::encode(&request.creation_payload()).len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let check_pause = || {
        if super::forgejo_recovery_runtime::paused(b.repository, request.pull_request()) {
            Err(Error::Conflict)
        } else {
            Ok(())
        }
    };
    check_pause()?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let value = request.to_value();
    let encoded = json::encode(&value);
    let inserted=one(&mut c,"WITH inserted AS (INSERT INTO forgejo_remediation_inbox(tenant_id,repository,head_sha,pull_request_number,workspace_id,worker,model,request) VALUES($1,$2,$3,$4::bigint,$5,$6,$7,$8::jsonb) ON CONFLICT DO NOTHING RETURNING head_sha) SELECT to_jsonb(inserted) FROM inserted",&[Some(b.tenant),Some(b.repository),Some(request.head()),Some(&request.pull_request().to_string()),Some(b.workspace),Some(b.worker),Some(b.model),Some(&encoded)])?.is_some();
    let stored=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_remediation_inbox r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(request.head())])?.ok_or(Error::Unavailable)?;
    if text(&stored, "workspace_id")? != Some(b.workspace)
        || text(&stored, "worker")? != Some(b.worker)
        || text(&stored, "model")? != Some(b.model)
        || stored.get("request") != Some(&value)
        || stored.get("pull_request_number") != Some(&request.pull_request().into())
    {
        return Err(Error::Conflict);
    }
    check_pause()?;
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(inserted)
}
