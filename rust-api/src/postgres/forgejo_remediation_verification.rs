//! Record independently fetched author evidence for an exact accepted request.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    usage::Config,
};
use crate::{
    forgejo::{remediation::Request, remediation_provenance::Key, remediation_verification},
    http::client::LocalClient,
    json::{self, Object},
};

/// Always fetches fresh evidence with the caller's current key. Stored evidence
/// is historical: dispatch must revalidate authorization and the PR head.
pub fn verify(
    config: &Config,
    b: &Binding<'_>,
    request: &Request,
    client: &LocalClient,
    key: &Key<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    verify_on(&mut c, b, request, client, key, &mut authorize)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}

pub(super) fn verify_on(
    c: &mut Session,
    b: &Binding<'_>,
    request: &Request,
    client: &LocalClient,
    key: &Key<'_>,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    if request.repository() != b.repository || key.tenant != b.tenant || key.agent != b.worker {
        return Err(Error::Forbidden);
    }
    if super::forgejo_recovery_runtime::paused(b.repository, request.pull_request()) {
        return Err(Error::Conflict);
    }
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let stored=one(c,"SELECT to_jsonb(r) FROM forgejo_remediation_inbox r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR UPDATE",&[Some(b.tenant),Some(b.repository),Some(request.head())])?.ok_or(Error::Conflict)?;
    if text(&stored, "workspace_id")? != Some(b.workspace)
        || text(&stored, "worker")? != Some(b.worker)
        || text(&stored, "model")? != Some(b.model)
        || stored.get("request") != Some(&request.to_value())
    {
        return Err(Error::Conflict);
    }
    let mut auth_error = None;
    let proof =
        remediation_verification::verify(client, b.repository, b.tenant, request, key, || {
            authorize(&workspace).map_err(|error| {
                auth_error = Some(error);
                remediation_verification::Error::Forbidden
            })
        })
        .map_err(|error| {
            auth_error.unwrap_or(match error {
                remediation_verification::Error::Forbidden => Error::Forbidden,
                remediation_verification::Error::Unavailable => Error::Unavailable,
                remediation_verification::Error::Invalid => Error::Invalid,
                _ => Error::Conflict,
            })
        })?;
    let proof = json::encode(proof.receipt());
    c.query("UPDATE forgejo_remediation_inbox SET state='author_verified',author_proof=$4::jsonb,author_verified_at=clock_timestamp() WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3",&[Some(b.tenant),Some(b.repository),Some(request.head()),Some(&proof)]).map_err(|_|Error::Unavailable)?;
    if super::forgejo_recovery_runtime::paused(b.repository, request.pull_request()) {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    Ok(())
}
