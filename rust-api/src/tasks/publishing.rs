//! Publish committed task mutations through the existing broker contract.
//! Notification failure never turns an already-committed mutation into an error.
use super::{Change, Error, Repository};
use crate::{
    broker::{self, Broker},
    json::{Object, Value},
    protocol::models::{OperationalStatus, Task, TaskStatusInfo},
    timestamp::Timestamp,
};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PublicationStatus {
    pub attempted: u64,
    pub failed: u64,
    pub last_error: Option<broker::Error>,
}
#[derive(Clone, Default)]
pub struct PublicationMonitor(Arc<Mutex<PublicationStatus>>);
impl PublicationMonitor {
    pub fn snapshot(&self) -> PublicationStatus {
        *self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
    fn record(&self, result: Result<broker::Subscribers, broker::Error>) {
        let mut status = self.0.lock().unwrap_or_else(|error| error.into_inner());
        status.attempted = status.attempted.saturating_add(1);
        status.last_error = result.err();
        if status.last_error.is_some() {
            status.failed = status.failed.saturating_add(1);
        }
    }
}
pub struct PublishingRepository<R: Repository> {
    repository: R,
    broker: Broker,
    agent_name: String,
    monitor: PublicationMonitor,
}
impl<R: Repository> PublishingRepository<R> {
    pub fn new(repository: R, broker: Broker, agent_name: String) -> Self {
        Self {
            repository,
            broker,
            agent_name,
            monitor: PublicationMonitor::default(),
        }
    }
    /// Keep this handle when moving the repository into a TaskService.
    pub fn monitor(&self) -> PublicationMonitor {
        self.monitor.clone()
    }
    fn publish(&self, task: &Task, now: &Timestamp) {
        let state = task.status.canonical();
        self.monitor.record(self.broker.publish_status_update(
            &self.agent_name,
            &task.id,
            &TaskStatusInfo {
                state,
                message: None,
                timestamp: Some(task.updated_at.isoformat()),
            },
            state.is_terminal(),
            now,
        ));
    }
}
impl<R: Repository> Repository for PublishingRepository<R> {
    fn insert(&self, task: &Task) -> Result<Task, Error> {
        let committed = self.repository.insert(task)?;
        self.publish(&committed, &committed.updated_at);
        Ok(committed)
    }
    fn get(&self, id: &str) -> Result<Option<Task>, Error> {
        self.repository.get(id)
    }
    fn list(&self, status: Option<OperationalStatus>) -> Result<Vec<Task>, Error> {
        self.repository.list(status)
    }
    fn change(&self, id: &str, change: &Change, now: &Timestamp) -> Result<Option<Task>, Error> {
        let committed = self.repository.change(id, change, now)?;
        if let Some(task) = &committed {
            self.publish(task, now);
        }
        Ok(committed)
    }
    fn delete(&self, id: &str) -> Result<bool, Error> {
        let removed = self.repository.delete(id)?;
        if removed {
            // Existing task.updated consumers reload storage. The deletion
            // marker is informational, never authority to delete local data.
            let result = Timestamp::now_naive_utc()
                .map_err(|_| broker::Error::InvalidEvent)
                .and_then(|now| {
                    self.broker.publish(
                        "task.updated",
                        Value::Object(Object::from([
                            ("task_id".into(), Value::String(id.into())),
                            ("deleted".into(), Value::Bool(true)),
                        ])),
                        &now,
                    )
                });
            self.monitor.record(result);
        }
        Ok(removed)
    }
}
