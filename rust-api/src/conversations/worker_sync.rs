//! Request-scoped worker authorization for session synchronization. Production
//! adapters must verify credentials and authoritative worker/workspace ownership.
use super::{access::SessionBinding, message_write, worker_message};
use crate::{json::Value, timestamp::Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unauthenticated,
    Forbidden,
    Unavailable,
    InvalidMessage(worker_message::Error),
}
pub struct WorkerIdentity {
    pub id: String,
    pub tenant: String,
}
pub trait IdentityVerifier {
    /// Verify the credential (including signature, expiry, audience and trust
    /// domain where applicable), then resolve its registered worker and tenant.
    /// Never derive this result from request-body IDs or unverified claims.
    fn verify_worker(&self) -> Result<WorkerIdentity, Error>;
}
pub struct Assignment {
    pub workspace: String,
    pub tenant: String,
    pub worker: String,
}
pub trait AssignmentResolver {
    /// Read current authoritative assignment, not the worker's claimed list of
    /// workspaces or the in-process connected-worker cache.
    fn resolve(&self, tenant: &str, workspace: &str) -> Result<Option<Assignment>, Error>;
}
pub struct Permit<'a, 'workspace> {
    session: &'a SessionBinding<'workspace>,
    worker: String,
}
impl Permit<'_, '_> {
    pub fn worker_id(&self) -> &str {
        &self.worker
    }
    pub fn prepare(&self, message: &Value, now: &Timestamp) -> Result<message_write::Write, Error> {
        worker_message::prepare(self.session, message, now)
            .map(|write| write.for_worker(&self.worker))
            .map_err(Error::InvalidMessage)
    }
}
/// This permit is valid only for this request. Reauthorize subsequent batches;
/// durable adapters must still recheck ownership inside the write transaction.
pub fn authorize<'a, 'workspace>(
    session: &'a SessionBinding<'workspace>,
    claimed_worker: &str,
    identity: &impl IdentityVerifier,
    assignments: &impl AssignmentResolver,
) -> Result<Permit<'a, 'workspace>, Error> {
    let verified = identity.verify_worker()?;
    if verified.id.is_empty() || verified.tenant.is_empty() {
        return Err(Error::Unauthenticated);
    }
    if !session.may_write()
        || claimed_worker != verified.id
        || verified.tenant != session.workspace().tenant_id()
    {
        return Err(Error::Forbidden);
    }
    let assignment = assignments
        .resolve(&verified.tenant, session.workspace().id())?
        .ok_or(Error::Forbidden)?;
    if assignment.workspace != session.workspace().id()
        || assignment.tenant != verified.tenant
        || assignment.worker != verified.id
    {
        return Err(Error::Forbidden);
    }
    Ok(Permit {
        session,
        worker: verified.id,
    })
}
