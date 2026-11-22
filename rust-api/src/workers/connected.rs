//! Connected-worker lifecycle and delivery. All callers must already be
//! authenticated and authorized; durable claims and persona scoping are external.
use super::{Eligibility, ScopedTask, Task, Worker, notification_eligibility};
use crate::{
    http::{
        events::EventStream,
        worker_streams::{self, WorkerStreams},
    },
    json::Value,
    timestamp::Timestamp,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Streams(worker_streams::Error),
    Unavailable,
    InvalidRegistration,
    StaleConnection,
    OwnershipUnavailable,
    TenantMismatch,
}
impl From<worker_streams::Error> for Error {
    fn from(error: worker_streams::Error) -> Self {
        Self::Streams(error)
    }
}
#[derive(Clone)]
pub struct Registration {
    /// From authenticated registration context, never worker-provided metadata.
    pub tenant: String,
    pub id: String,
    pub agent_name: String,
    pub codebases: Vec<String>,
    pub capabilities: Vec<String>,
}
#[derive(Clone)]
pub struct ConnectedWorker {
    pub registration: Registration,
    pub connected_at: Timestamp,
    pub last_heartbeat: Timestamp,
    pub busy: bool,
    pub current_task: Option<String>,
    generation: u64,
}
#[derive(Clone)]
pub struct Connection {
    id: String,
    generation: u64,
    registry: Weak<Mutex<State>>,
}
/// Captures the exact registry generation to retire after a durable commit.
pub struct Removal {
    id: String,
    tenant: String,
    generation: Option<u64>,
    registry: Weak<Mutex<State>>,
}
struct State {
    generations: BTreeMap<String, u64>,
    workers: BTreeMap<String, ConnectedWorker>,
    next_generation: u64,
    tenant_bindings: BTreeMap<String, String>,
}
#[derive(Clone)]
pub struct ConnectedRegistry {
    state: Arc<Mutex<State>>,
    streams: WorkerStreams,
}
struct Guard {
    state: Weak<Mutex<State>>,
    connection: Connection,
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade()
            && let Ok(mut state) = state.lock()
            && state
                .workers
                .get(&self.connection.id)
                .is_some_and(|w| w.generation == self.connection.generation)
        {
            state.workers.remove(&self.connection.id);
        }
    }
}
impl ConnectedRegistry {
    pub fn new(max_workers: usize, queue_capacity: usize) -> Result<Self, Error> {
        Ok(Self {
            state: Arc::new(Mutex::new(State {
                workers: BTreeMap::new(),
                generations: BTreeMap::new(),
                next_generation: 0,
                tenant_bindings: BTreeMap::new(),
            })),
            streams: WorkerStreams::new(max_workers, 1, queue_capacity)?,
        })
    }
    /// Reconnect replaces the old subscriber but preserves replay state.
    pub fn connect(
        &self,
        registration: Registration,
        now: &Timestamp,
        cursor: Option<&str>,
    ) -> Result<(Connection, EventStream), Error> {
        if registration.tenant.is_empty()
            || registration.tenant.len() > 512
            || registration.id.is_empty()
            || registration.agent_name.is_empty()
            || registration.agent_name.len() > 512
            || registration.codebases.len() > 4096
            || registration.capabilities.len() > 1024
            || registration
                .codebases
                .iter()
                .chain(&registration.capabilities)
                .any(|v| v.len() > 4096)
        {
            return Err(Error::InvalidRegistration);
        }
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if state
            .tenant_bindings
            .get(&registration.id)
            .is_some_and(|tenant| tenant != &registration.tenant)
        {
            return Err(Error::TenantMismatch);
        }
        let generation = state
            .next_generation
            .checked_add(1)
            .ok_or(Error::Unavailable)?;
        self.streams.register(&registration.id)?;
        let stream = self
            .streams
            .replace_subscription(&registration.id, cursor)?;
        let connection = Connection {
            id: registration.id.clone(),
            generation,
            registry: Arc::downgrade(&self.state),
        };
        state
            .tenant_bindings
            .insert(registration.id.clone(), registration.tenant.clone());
        state.next_generation = generation;
        state
            .generations
            .insert(registration.id.clone(), generation);
        state.workers.insert(
            registration.id.clone(),
            ConnectedWorker {
                registration,
                connected_at: now.clone(),
                last_heartbeat: now.clone(),
                busy: false,
                current_task: None,
                generation,
            },
        );
        Ok((
            connection.clone(),
            stream.with_guard(Guard {
                state: Arc::downgrade(&self.state),
                connection,
            }),
        ))
    }
    pub fn snapshot(&self, tenant: &str) -> Result<Vec<ConnectedWorker>, Error> {
        Ok(self
            .state
            .lock()
            .map_err(|_| Error::Unavailable)?
            .workers
            .values()
            .filter(|worker| worker.registration.tenant == tenant)
            .cloned()
            .collect())
    }
    pub fn heartbeat(&self, connection: &Connection, now: &Timestamp) -> Result<(), Error> {
        self.update(connection, |worker| worker.last_heartbeat = now.clone())
    }
    pub fn set_task(&self, connection: &Connection, task: Option<String>) -> Result<(), Error> {
        self.update(connection, |worker| {
            worker.busy = task.is_some();
            worker.current_task = task;
        })
    }
    pub fn set_codebases(
        &self,
        connection: &Connection,
        codebases: Vec<String>,
    ) -> Result<(), Error> {
        if codebases.len() > 4096 || codebases.iter().any(|v| v.len() > 4096) {
            return Err(Error::InvalidRegistration);
        }
        self.update(connection, |worker| {
            worker.registration.codebases = codebases
        })
    }
    fn update(
        &self,
        connection: &Connection,
        change: impl FnOnce(&mut ConnectedWorker),
    ) -> Result<(), Error> {
        self.check_registry(connection)?;
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        let worker = state
            .workers
            .get_mut(&connection.id)
            .filter(|w| w.generation == connection.generation)
            .ok_or(Error::StaleConnection)?;
        change(worker);
        Ok(())
    }
    /// Capture before the database transaction; no live state changes yet.
    pub fn prepare_removal(&self, tenant: &str, id: &str) -> Result<Removal, Error> {
        let state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if state
            .tenant_bindings
            .get(id)
            .is_some_and(|bound| bound != tenant)
        {
            return Err(Error::TenantMismatch);
        }
        Ok(Removal {
            id: id.into(),
            tenant: tenant.into(),
            generation: state.generations.get(id).copied(),
            registry: Arc::downgrade(&self.state),
        })
    }
    /// A reconnect, including one that has already disconnected, invalidates
    /// the ticket. Never remove a newer subscriber or its replay window.
    pub fn remove_prepared(&self, removal: Removal) -> Result<bool, Error> {
        if !removal.registry.ptr_eq(&Arc::downgrade(&self.state)) {
            return Err(Error::StaleConnection);
        }
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if state.generations.get(&removal.id).copied() != removal.generation
            || state
                .tenant_bindings
                .get(&removal.id)
                .is_some_and(|tenant| tenant != &removal.tenant)
        {
            return Ok(false);
        }
        self.streams.unregister(&removal.id)?;
        state.workers.remove(&removal.id);
        state.tenant_bindings.remove(&removal.id);
        state.generations.remove(&removal.id);
        Ok(true)
    }
    /// Permanently forget the connection and its replay window.
    pub fn remove(&self, tenant: &str, id: &str) -> Result<(), Error> {
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if state
            .tenant_bindings
            .get(id)
            .is_some_and(|bound| bound != tenant)
        {
            return Err(Error::TenantMismatch);
        }
        self.streams.unregister(id)?;
        state.workers.remove(id);
        state.tenant_bindings.remove(id);
        state.generations.remove(id);
        Ok(())
    }
    /// Ownership callbacks run outside locks. Recheck generation and current
    /// routing state after lookup so reconnects or busy changes cannot be bypassed.
    /// Payload must already include required persona permission scoping.
    pub fn notify(
        &self,
        task: &Task<'_>,
        payload: &ScopedTask,
        owns: impl Fn(&str, &str, &str) -> Result<bool, ()>,
    ) -> Result<Vec<String>, Error> {
        self.notify_policy(task, payload, owns, false)
    }
    /// Session resume requires current ownership even when a worker advertises
    /// the workspace or matches the requested persistent agent personality.
    pub fn notify_owned(
        &self,
        task: &Task<'_>,
        payload: &ScopedTask,
        owns: impl Fn(&str, &str, &str) -> Result<bool, ()>,
    ) -> Result<Vec<String>, Error> {
        self.notify_policy(task, payload, owns, true)
    }
    fn notify_policy(
        &self,
        task: &Task<'_>,
        payload: &ScopedTask,
        owns: impl Fn(&str, &str, &str) -> Result<bool, ()>,
        require_owner: bool,
    ) -> Result<Vec<String>, Error> {
        let mut notified = vec![];
        for snapshot in self.snapshot(payload.tenant())? {
            if snapshot.registration.tenant != payload.tenant() {
                continue;
            }
            let initial = eligibility(&snapshot, task, None);
            if initial == Eligibility::Ineligible {
                continue;
            }
            let ownership = if initial == Eligibility::NeedsOwnershipLookup || require_owner {
                Some(
                    owns(
                        payload.tenant(),
                        &snapshot.registration.id,
                        task.codebase_id.ok_or(Error::OwnershipUnavailable)?,
                    )
                    .map_err(|_| Error::OwnershipUnavailable)?,
                )
            } else {
                None
            };
            if require_owner && ownership != Some(true) {
                continue;
            }
            let state = self.state.lock().map_err(|_| Error::Unavailable)?;
            let Some(current) = state
                .workers
                .get(&snapshot.registration.id)
                .filter(|w| w.generation == snapshot.generation)
            else {
                continue;
            };
            if current.registration.tenant == payload.tenant()
                && eligibility(current, task, ownership) == Eligibility::Eligible
                && self.streams.publish(
                    &current.registration.id,
                    "task_available",
                    payload.value(),
                )? > 0
            {
                notified.push(current.registration.id.clone());
            }
        }
        Ok(notified)
    }
    pub fn progress(&self, connection: &Connection, payload: &Value) -> Result<usize, Error> {
        self.check_registry(connection)?;
        let state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if !state
            .workers
            .get(&connection.id)
            .is_some_and(|w| w.generation == connection.generation)
        {
            return Err(Error::StaleConnection);
        }
        Ok(self.streams.publish(&connection.id, "progress", payload)?)
    }
    fn check_registry(&self, connection: &Connection) -> Result<(), Error> {
        if connection.registry.ptr_eq(&Arc::downgrade(&self.state)) {
            Ok(())
        } else {
            Err(Error::StaleConnection)
        }
    }
}
fn eligibility(worker: &ConnectedWorker, task: &Task<'_>, owns: Option<bool>) -> Eligibility {
    notification_eligibility(
        &Worker {
            id: &worker.registration.id,
            agent_name: &worker.registration.agent_name,
            busy: worker.busy,
            codebases: &worker.registration.codebases,
            capabilities: &worker.registration.capabilities,
        },
        task,
        owns,
    )
}
