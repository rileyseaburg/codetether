//! Durable pre-admission diagnostics without overwriting newer owner progress.
use super::{
    Transaction,
    execution_claim::{Error, command},
    forgejo_review_snapshot::{self as snapshot, Scope},
    usage::Config,
};
use crate::json::Object;

pub fn record(
    config: &Config,
    scope: &Scope<'_>,
    expected: &Object,
    blocker: &str,
    domain: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    if blocker.is_empty() || blocker.len() > 4096 || domain.is_empty() || domain.len() > 128 {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshot::owner(&mut c, scope)?;
    authorize(&owner)?;
    for key in [
        "id",
        "tenant_id",
        "status",
        "workspace_id",
        "metadata",
        "result",
        "error",
    ] {
        if owner.get(key) != expected.get(key) {
            return Err(Error::Conflict);
        }
    }
    c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('recovery_state','needs_input','recovery_blocker',$3::text,'recovery_domain',$4::text),updated_at=NOW() WHERE tenant_id=$1 AND id=$2 AND (metadata->>'recovery_state' IS DISTINCT FROM 'needs_input' OR metadata->>'recovery_blocker' IS DISTINCT FROM $3 OR metadata->>'recovery_domain' IS DISTINCT FROM $4)",
        &[Some(scope.tenant),Some(scope.owner),Some(blocker),Some(domain)]).map_err(|_| Error::Unavailable)?;
    authorize(&snapshot::owner(&mut c, scope)?)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
