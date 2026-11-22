//! Process-local lifecycle notifications, published only after storage commits.
use super::{Change, Error, Repository};
use crate::{
    json::{Object, Value},
    protocol::models::{OperationalStatus, Task},
    task_state::TaskState,
    timestamp::Timestamp,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex},
};

/// Matches events emitted by the Python managers' legacy Task constructor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEvent {
    pub id: String,
    pub state: TaskState,
    pub final_event: bool,
}
impl StatusEvent {
    pub fn to_value(&self) -> Value {
        Value::Object(Object::from([
            ("id".into(), Value::String(self.id.clone())),
            (
                "status".into(),
                Value::Object(Object::from([(
                    "state".into(),
                    Value::String(self.state.as_str().into()),
                )])),
            ),
            ("final".into(), Value::Bool(self.final_event)),
            ("metadata".into(), Value::Object(Object::new())),
        ]))
    }
}
#[derive(Clone)]
enum Handler {
    Status(Arc<dyn Fn(&StatusEvent) + Send + Sync>),
    Change(Arc<dyn Fn(&str) + Send + Sync>),
}
#[derive(Default)]
struct Handlers {
    next: u64,
    entries: BTreeMap<u64, (String, Handler)>,
}

/// A subscription removes itself when its owner disconnects or drops it.
pub struct Subscription {
    id: u64,
    handlers: Arc<Mutex<Handlers>>,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .remove(&self.id);
    }
}

pub struct TaskService<R: Repository> {
    repository: R,
    handlers: Arc<Mutex<Handlers>>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reconciliation {
    pub refreshed: usize,
    pub missing: usize,
}
impl<R: Repository> TaskService<R> {
    pub fn new(repository: R) -> Self {
        Self {
            repository,
            handlers: Arc::default(),
        }
    }
    /// Caller supplies an ID and clock; production ID generation is a separate adapter.
    pub fn create(
        &self,
        id: String,
        title: Option<String>,
        description: Option<String>,
        now: &Timestamp,
    ) -> Result<Task, Error> {
        let mut value = Object::from([
            ("id".into(), Value::String(id)),
            ("status".into(), Value::String("pending".into())),
        ]);
        if let Some(title) = title {
            value.insert("title".into(), Value::String(title));
        }
        if let Some(description) = description {
            value.insert("description".into(), Value::String(description));
        }
        let task =
            Task::from_value_at(&Value::Object(value), now).map_err(|_| Error::InvalidRecord)?;
        self.repository.insert(&task)
    }
    pub fn get(&self, id: &str) -> Result<Option<Task>, Error> {
        self.repository.get(id)
    }
    pub fn list(&self, status: Option<OperationalStatus>) -> Result<Vec<Task>, Error> {
        self.repository.list(status)
    }
    pub fn delete(&self, id: &str) -> Result<bool, Error> {
        let removed = self.repository.delete(id)?;
        if removed {
            self.notify_change(id);
        }
        Ok(removed)
    }
    /// Callbacks execute outside the registry lock and may unsubscribe or read storage.
    /// Delivery is synchronous and process-local, not a durable event outbox.
    pub fn subscribe(
        &self,
        id: String,
        handler: impl Fn(&StatusEvent) + Send + Sync + 'static,
    ) -> Result<Subscription, Error> {
        self.register(id, Handler::Status(Arc::new(handler)))
    }
    /// Invalidation listeners reload storage and can observe deletion without
    /// inventing a task status. They share the same subscription bound/lifetime.
    pub fn subscribe_changes(
        &self,
        id: String,
        handler: impl Fn(&str) + Send + Sync + 'static,
    ) -> Result<Subscription, Error> {
        self.register(id, Handler::Change(Arc::new(handler)))
    }
    fn register(&self, id: String, handler: Handler) -> Result<Subscription, Error> {
        let mut handlers = self.handlers.lock().unwrap_or_else(|e| e.into_inner());
        if handlers.entries.len() >= 4096 {
            return Err(Error::SubscriberLimit);
        }
        let key = handlers.next;
        handlers.next = key.checked_add(1).ok_or(Error::SubscriberLimit)?;
        handlers.entries.insert(key, (id, handler));
        Ok(Subscription {
            id: key,
            handlers: self.handlers.clone(),
        })
    }
    pub fn change(
        &self,
        id: &str,
        change: &Change,
        final_event: bool,
        now: &Timestamp,
    ) -> Result<Option<Task>, Error> {
        let task = self.repository.change(id, change, now)?;
        if let Some(task) = &task {
            self.notify(StatusEvent {
                id: task.id.clone(),
                state: task.status.canonical(),
                final_event,
            });
        }
        Ok(task)
    }
    /// Reload committed state after an external notification. The notification
    /// carries no authority over status, identity, or the returned task data.
    pub fn refresh(&self, id: &str) -> Result<bool, Error> {
        let Some(task) = self.repository.get(id)? else {
            self.notify_change(id);
            return Ok(false);
        };
        if task.id != id {
            return Err(Error::InvalidRecord);
        }
        let state = task.status.canonical();
        self.notify(StatusEvent {
            id: task.id,
            state,
            final_event: state.is_terminal(),
        });
        Ok(true)
    }
    /// Recover current state for active listeners after a notification gap.
    /// Snapshot unique IDs under the lock; storage reads and callbacks run
    /// outside it. Newly registered streams perform their own initial read.
    pub fn refresh_subscribers(&self) -> Result<Reconciliation, Error> {
        let ids: BTreeSet<String> = self
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .values()
            .map(|(id, _)| id.clone())
            .collect();
        let mut result = Reconciliation::default();
        for id in ids {
            if self.refresh(&id)? {
                result.refreshed += 1;
            } else {
                result.missing += 1;
            }
        }
        Ok(result)
    }
    fn notify(&self, event: StatusEvent) {
        let callbacks: Vec<_> = self
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .values()
            .filter(|(task_id, _)| task_id == &event.id)
            .map(|(_, handler)| handler.clone())
            .collect();
        for callback in callbacks {
            let _ = catch_unwind(AssertUnwindSafe(|| match callback {
                Handler::Status(callback) => callback(&event),
                Handler::Change(callback) => callback(&event.id),
            }));
        }
    }
    fn notify_change(&self, id: &str) {
        let callbacks: Vec<_> = self
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .values()
            .filter_map(|(task_id, handler)| match handler {
                Handler::Change(callback) if task_id == id => Some(callback.clone()),
                _ => None,
            })
            .collect();
        for callback in callbacks {
            let _ = catch_unwind(AssertUnwindSafe(|| callback(id)));
        }
    }
    pub fn cancel(&self, id: &str, now: &Timestamp) -> Result<Option<Task>, Error> {
        self.change(id, &Change::Cancel, true, now)
    }
}
