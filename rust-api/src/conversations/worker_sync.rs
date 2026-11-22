//! Request-scoped worker authorization for session synchronization. Production
//! adapters must verify credentials and authoritative worker/workspace ownership.
use super::{access::SessionBinding, message_write, worker_message};
use crate::{
    json::{self, Value},
    timestamp::Timestamp,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unauthenticated,
    Forbidden,
    Unavailable,
    InvalidMessage(worker_message::Error),
    BatchLimit,
}
pub struct Batch<'a> {
    messages: &'a [Value],
    writes: Vec<message_write::Write>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchFailure {
    /// Number of writes with confirmed commits before this failure. The failed
    /// write may also have committed when error is OutcomeUnknown.
    pub committed: usize,
    pub error: message_write::CommitError,
}
pub struct BatchCommitted<E> {
    pub committed: usize,
    pub publication: Result<(), E>,
}
pub struct Caches<'a> {
    pub memory: Option<&'a super::memory::MemoryHistory>,
    pub redis: Option<&'a crate::redis::Client>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct CacheResults {
    pub memory: Option<Result<(), super::memory::Error>>,
    pub redis: Option<Result<(), super::history::Error>>,
}
pub struct Synced {
    pub committed: usize,
    pub caches: CacheResults,
}
pub struct SyncedWithUsage {
    pub sync: Synced,
    /// One result per input message. None means no billable usage. Errors do
    /// not invalidate the durable sync and must not trigger message replay.
    pub usage: Vec<Option<Result<crate::billing::usage::Recorded, crate::billing::usage::Error>>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncError {
    Preparation(Error),
    Persistence(BatchFailure),
}
impl Batch<'_> {
    /// Writes run in input order without retries. Publish the complete worker
    /// snapshot only after every write commits. A partial failure is not rollback
    /// and must not be acknowledged as a successful sync or blindly replayed.
    pub fn commit<E>(
        self,
        database: &mut impl message_write::Database,
        publish: impl FnOnce(&[Value]) -> Result<(), E>,
    ) -> Result<BatchCommitted<E>, BatchFailure> {
        let count = self.writes.len();
        for (committed, write) in self.writes.into_iter().enumerate() {
            write
                .commit(database, || Ok::<(), ()>(()))
                .map_err(|error| BatchFailure { committed, error })?;
        }
        Ok(BatchCommitted {
            committed: count,
            publication: publish(self.messages),
        })
    }
}
pub struct WorkerIdentity {
    pub id: String,
    pub tenant: String,
}
/// A credential-verified worker and the credential's actual expiry time.
/// This deadline must come from verified token/certificate claims, never JSON
/// request fields. Non-expiring credentials require an explicit session limit.
pub struct StreamIdentity {
    pub worker: WorkerIdentity,
    pub expires_at: std::time::SystemTime,
}
pub trait IdentityVerifier {
    /// Long-lived connections require an explicit verified expiry. Implementers
    /// supporting only individual requests cannot silently grant a stream.
    fn verify_worker_stream(&self) -> Result<StreamIdentity, Error> {
        Err(Error::Unauthenticated)
    }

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
    pub fn workspace_id(&self) -> &str {
        self.session.workspace().id()
    }
    pub fn session_id(&self) -> &str {
        self.session.id()
    }
    /// Record usage only after message persistence succeeds. The supplied
    /// recorder must implement the idempotent usage transaction protocol.
    /// Request tenant/session IDs always come from this verified permit.
    pub fn synchronize_with_usage(
        &self,
        messages: &[Value],
        now: &Timestamp,
        database: &mut impl message_write::Database,
        caches: Caches<'_>,
        mut record: impl FnMut(
            &crate::billing::usage::Request,
        )
            -> Result<crate::billing::usage::Recorded, crate::billing::usage::Error>,
    ) -> Result<SyncedWithUsage, SyncError> {
        use crate::billing::usage::{Error as UsageError, Request};
        let sync = self.synchronize(messages, now, database, caches)?;
        let usage = messages
            .iter()
            .map(|message| {
                let Value::Object(message) = message else {
                    return Some(Err(UsageError::InvalidRequest));
                };
                let selected = match worker_message::usage(message) {
                    Ok(Some(usage)) => usage,
                    Ok(None) => return None,
                    Err(_) => return Some(Err(UsageError::InvalidRequest)),
                };
                let Some(Value::String(id)) = message.get("id") else {
                    return Some(Err(UsageError::InvalidRequest));
                };
                Some(record(&Request {
                    tenant: self.session.workspace().tenant_id().into(),
                    session: self.session.id().into(),
                    message: id.clone(),
                    provider: selected.provider,
                    model: selected.model,
                    counts: selected.counts,
                }))
            })
            .collect();
        Ok(SyncedWithUsage { sync, usage })
    }
    /// Complete storage/cache operation for an already-authorized sync request.
    /// Both optional caches are attempted independently after all durable writes.
    /// Cache failures do not turn confirmed persistence into a retryable write.
    pub fn synchronize(
        &self,
        messages: &[Value],
        now: &Timestamp,
        database: &mut impl message_write::Database,
        caches: Caches<'_>,
    ) -> Result<Synced, SyncError> {
        let batch = self
            .prepare_batch(messages, now)
            .map_err(SyncError::Preparation)?;
        let mut results = CacheResults {
            memory: None,
            redis: None,
        };
        let committed = batch
            .commit(database, |snapshot| {
                let memory = caches
                    .memory
                    .map(|memory| memory.replace(self.session, snapshot.to_vec()));
                let redis = caches
                    .redis
                    .map(|redis| self.publish_snapshot(redis, snapshot, now));
                results = CacheResults { memory, redis };
                Ok::<(), std::convert::Infallible>(())
            })
            .map_err(SyncError::Persistence)?;
        Ok(Synced {
            committed: committed.committed,
            caches: results,
        })
    }
    /// Use as the batch commit publication callback. The worker ID comes from
    /// this permit, not the incoming snapshot. Errors require cache repair, not
    /// replay of already committed message writes.
    pub fn publish_snapshot(
        &self,
        client: &crate::redis::Client,
        messages: &[Value],
        now: &Timestamp,
    ) -> Result<(), super::history::Error> {
        super::history::replace(client, self.session, messages, &self.worker, now)
    }
    /// Validate the full batch before any write. Bounds match the transport's
    /// bounded JSON contract and cap per-message processing overhead.
    pub fn prepare_batch<'a>(
        &self,
        messages: &'a [Value],
        now: &Timestamp,
    ) -> Result<Batch<'a>, Error> {
        if messages.len() > 4096 {
            return Err(Error::BatchLimit);
        }
        let mut bytes: usize = 2;
        let mut writes = Vec::with_capacity(messages.len());
        for message in messages {
            bytes = bytes
                .checked_add(json::encode(message).len() + 1)
                .ok_or(Error::BatchLimit)?;
            if bytes > 1024 * 1024 {
                return Err(Error::BatchLimit);
            }
            writes.push(self.prepare(message, now)?);
        }
        Ok(Batch { messages, writes })
    }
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
    let worker = authorize_workspace(session.workspace(), claimed_worker, identity, assignments)?;
    Ok(Permit {
        session,
        worker: worker.worker,
    })
}

pub struct WorkspacePermit<'a> {
    workspace: &'a super::access::WorkspaceBinding,
    worker: String,
}
impl WorkspacePermit<'_> {
    pub(super) fn workspace(&self) -> &super::access::WorkspaceBinding {
        self.workspace
    }
    pub fn workspace_id(&self) -> &str {
        self.workspace.id()
    }
    pub fn worker_id(&self) -> &str {
        &self.worker
    }
    pub fn prepare_session(
        &self,
        session: &crate::json::Object,
        now: &Timestamp,
    ) -> Result<super::session_write::Write, super::session_write::Error> {
        let mut normalized = session.clone();
        for (primary, fallback) in [("created_at", "created"), ("updated_at", "updated")] {
            let value = session
                .get(primary)
                .filter(|v| worker_message::truthy(v))
                .or_else(|| session.get(fallback));
            normalized.insert(
                primary.into(),
                worker_message::timestamp(value)
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
        }
        super::session_write::prepare(self.workspace, &normalized, now)
            .map(|write| write.for_worker(&self.worker))
    }
}
pub fn authorize_workspace<'a>(
    workspace: &'a super::access::WorkspaceBinding,
    claimed_worker: &str,
    identity: &impl IdentityVerifier,
    assignments: &impl AssignmentResolver,
) -> Result<WorkspacePermit<'a>, Error> {
    let verified = identity.verify_worker()?;
    if verified.id.is_empty() || verified.tenant.is_empty() {
        return Err(Error::Unauthenticated);
    }
    if !workspace.may_write()
        || claimed_worker != verified.id
        || verified.tenant != workspace.tenant_id()
    {
        return Err(Error::Forbidden);
    }
    let assignment = assignments
        .resolve(&verified.tenant, workspace.id())?
        .ok_or(Error::Forbidden)?;
    if assignment.workspace != workspace.id()
        || assignment.tenant != verified.tenant
        || assignment.worker != verified.id
    {
        return Err(Error::Forbidden);
    }
    Ok(WorkspacePermit {
        workspace,
        worker: verified.id,
    })
}
