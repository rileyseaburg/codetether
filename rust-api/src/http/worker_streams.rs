//! Per-worker replay and live subscription with one atomic handoff lock.
//! Callers must authenticate/authorize registration, publication, and subscription.
use super::{
    events::{EventSender, EventStream},
    replay::{self, Sequencer},
};
use crate::json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Limit,
    UnknownWorker,
    Unavailable,
    Replay(replay::Error),
}
impl From<replay::Error> for Error {
    fn from(value: replay::Error) -> Self {
        Self::Replay(value)
    }
}
struct Worker {
    sequencer: Sequencer,
    subscribers: BTreeMap<u64, EventSender>,
}
struct State {
    workers: BTreeMap<String, Worker>,
    next_id: u64,
}
#[derive(Clone)]
pub struct WorkerStreams {
    state: Arc<Mutex<State>>,
    max_workers: usize,
    max_subscribers: usize,
    queue_capacity: usize,
}
struct Subscription {
    state: Weak<Mutex<State>>,
    worker: String,
    id: u64,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade()
            && let Ok(mut state) = state.lock()
            && let Some(worker) = state.workers.get_mut(&self.worker)
        {
            worker.subscribers.remove(&self.id);
        }
    }
}
impl WorkerStreams {
    pub fn new(
        max_workers: usize,
        max_subscribers_per_worker: usize,
        queue_capacity: usize,
    ) -> Result<Self, Error> {
        if !(1..=4096).contains(&max_workers)
            || !(1..=64).contains(&max_subscribers_per_worker)
            || !(1..=1024).contains(&queue_capacity)
        {
            return Err(Error::Limit);
        }
        Ok(Self {
            state: Arc::new(Mutex::new(State {
                workers: BTreeMap::new(),
                next_id: 0,
            })),
            max_workers,
            max_subscribers: max_subscribers_per_worker,
            queue_capacity,
        })
    }
    /// Idempotent registration preserves an existing epoch and replay window.
    pub fn register(&self, worker_id: &str) -> Result<String, Error> {
        if worker_id.is_empty() || worker_id.len() > 512 {
            return Err(Error::Limit);
        }
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if let Some(worker) = state.workers.get(worker_id) {
            return Ok(worker.sequencer.epoch().into());
        }
        if state.workers.len() >= self.max_workers {
            return Err(Error::Limit);
        }
        let epoch = replay::mint_epoch().map_err(|_| Error::Unavailable)?;
        let sequencer = Sequencer::new(epoch.clone(), 1024, 4 * 1024 * 1024)?;
        state.workers.insert(
            worker_id.into(),
            Worker {
                sequencer,
                subscribers: BTreeMap::new(),
            },
        );
        Ok(epoch)
    }
    /// Snapshot replay and register live delivery under the publication lock.
    pub fn subscribe(&self, worker_id: &str, cursor: Option<&str>) -> Result<EventStream, Error> {
        self.subscribe_mode(worker_id, cursor, false)
    }
    /// Replace live connections while retaining the worker's epoch and replay.
    pub fn replace_subscription(
        &self,
        worker_id: &str,
        cursor: Option<&str>,
    ) -> Result<EventStream, Error> {
        self.subscribe_mode(worker_id, cursor, true)
    }
    fn subscribe_mode(
        &self,
        worker_id: &str,
        cursor: Option<&str>,
        replace: bool,
    ) -> Result<EventStream, Error> {
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        let id = state.next_id;
        state.next_id = id.checked_add(1).ok_or(Error::Limit)?;
        let worker = state
            .workers
            .get_mut(worker_id)
            .ok_or(Error::UnknownWorker)?;
        if !replace && worker.subscribers.len() >= self.max_subscribers {
            return Err(Error::Limit);
        }
        let prefix = worker.sequencer.resume(cursor)?;
        let (sender, stream) =
            EventStream::channel(self.queue_capacity).map_err(|_| Error::Limit)?;
        let stream = stream.with_prefix(prefix).map_err(|_| Error::Limit)?;
        if replace {
            worker.subscribers.clear();
        }
        worker.subscribers.insert(id, sender);
        drop(state);
        Ok(stream.with_guard(Subscription {
            state: Arc::downgrade(&self.state),
            worker: worker_id.into(),
            id,
        }))
    }
    /// Returns queued subscriber count, not acknowledgements of consumption.
    /// Sequenced events are retained even with no connected subscribers.
    pub fn publish(&self, worker_id: &str, name: &str, data: &Value) -> Result<usize, Error> {
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        let worker = state
            .workers
            .get_mut(worker_id)
            .ok_or(Error::UnknownWorker)?;
        let frame = worker.sequencer.emit(name, data)?;
        worker
            .subscribers
            .retain(|_, sender| sender.send(frame.clone()).is_ok());
        Ok(worker.subscribers.len())
    }
    /// Permanent deregistration closes subscribers and discards the epoch.
    pub fn unregister(&self, worker_id: &str) -> Result<(), Error> {
        self.state
            .lock()
            .map_err(|_| Error::Unavailable)?
            .workers
            .remove(worker_id);
        Ok(())
    }
}
