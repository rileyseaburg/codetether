//! Request-scoped execution repository composed from the validated PostgreSQL
//! read/write adapters. A real database transport remains an explicit dependency.
use super::{
    AgentTask, cancel, read,
    repository::{Error, Repository},
};
use crate::{
    json::Value,
    policy::access::{ResourceResolver, ResourceScope, TaskResource},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
use std::cell::{Cell, RefCell};

pub trait Publisher {
    type Error;
    fn publish(&self, task: &AgentTask) -> Result<(), Self::Error>;
}
impl<F, E> Publisher for F
where
    F: Fn(&AgentTask) -> Result<(), E>,
{
    type Error = E;
    fn publish(&self, task: &AgentTask) -> Result<(), E> {
        self(task)
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PublicationStatus {
    pub attempted: u64,
    pub failed: u64,
}

pub struct Store<D, P> {
    database: RefCell<D>,
    tenant: String,
    publisher: P,
    publication: Cell<PublicationStatus>,
}
impl<D: read::Database + cancel::Database, P: Publisher> Store<D, P> {
    /// Tenant comes from the verified caller. Resource authorization is still
    /// required before access. No global/null-tenant fallback is supplied.
    pub fn new(database: D, tenant: &str, publisher: P) -> Result<Self, Error> {
        read::Reader::new(&database, tenant)?;
        Ok(Self {
            database: RefCell::new(database),
            tenant: tenant.into(),
            publisher,
            publication: Cell::new(PublicationStatus::default()),
        })
    }
    pub fn publication_status(&self) -> PublicationStatus {
        self.publication.get()
    }
}
// Borrow only for the database operation, releasing it before publication.
struct Commit<'a, D>(&'a RefCell<D>);
impl<D: cancel::Database> cancel::Database for Commit<'_, D> {
    fn commit_cancellation(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Value, cancel::Error> {
        self.0
            .try_borrow_mut()
            .map_err(|_| cancel::Error::Unavailable)?
            .commit_cancellation(sql, parameters)
    }
}
impl<D: read::Database + cancel::Database, P: Publisher> Repository for Store<D, P> {
    fn get(&self, id: &str) -> Result<Option<AgentTask>, Error> {
        let database = self.database.try_borrow().map_err(|_| Error::Unavailable)?;
        read::Reader::new(&*database, &self.tenant)?.get(id)
    }
    fn list(&self) -> Result<Vec<AgentTask>, Error> {
        let database = self.database.try_borrow().map_err(|_| Error::Unavailable)?;
        read::Reader::new(&*database, &self.tenant)?.list()
    }
    fn cancel_pending(&self, id: &str, now: &Timestamp) -> Result<Option<AgentTask>, Error> {
        let write = cancel::Write::prepare(id, &self.tenant, now).map_err(map_error)?;
        let outcome = write
            .commit(&mut Commit(&self.database), |task| {
                let mut status = self.publication.get();
                status.attempted = status.attempted.saturating_add(1);
                self.publication.set(status);
                let result = self.publisher.publish(task);
                if result.is_err() {
                    let mut status = self.publication.get();
                    status.failed = status.failed.saturating_add(1);
                    self.publication.set(status);
                }
                result
            })
            .map_err(map_error)?;
        match outcome {
            cancel::Outcome::Missing => Ok(None),
            cancel::Outcome::NotCancelable => Err(Error::NotCancelable),
            cancel::Outcome::Cancelled { task, .. } => Ok(Some(task)),
        }
    }
}
fn map_error(error: cancel::Error) -> Error {
    match error {
        cancel::Error::InvalidScope | cancel::Error::InvalidResult => Error::InvalidRecord,
        cancel::Error::Unavailable => Error::Unavailable,
        cancel::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}

impl<D: read::Database + cancel::Database, P: Publisher> ResourceResolver for Store<D, P> {
    fn resolve(&self, id: &str) -> Result<TaskResource, AccessError> {
        // Reader validates the row's tenant against this store's fixed scope.
        // Missing/foreign rows are not converted to unscoped global resources.
        let task = self
            .get(id)
            .map_err(|_| AccessError::Unavailable)?
            .ok_or(AccessError::Forbidden)?;
        Ok(TaskResource {
            id: task.id().to_owned(),
            scope: ResourceScope::Tenant(self.tenant.clone()),
            // The execution table has no authoritative per-user owner column.
            // Arbitrary task metadata must not be promoted into an owner claim.
            owner_id: None,
        })
    }
}
