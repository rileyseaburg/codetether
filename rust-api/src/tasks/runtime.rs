//! Lifecycle owner for the Redis-backed task subsystem. This does not install
//! HTTP routes or supply request authentication/execution services.
use super::{
    RedisTaskStore, TaskService,
    publishing::{PublicationMonitor, PublicationStatus, PublishingRepository},
    update_worker::{self, State, UpdateWorker},
};
use crate::{broker::Broker, redis::Client};
use std::sync::Arc;

pub type SharedTasks = Arc<TaskService<PublishingRepository<RedisTaskStore>>>;
#[derive(Debug)]
pub enum StartError {
    Store(super::Error),
    Receiver(update_worker::StartError),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Health {
    pub receiver: State,
    pub publication: PublicationStatus,
    pub rejected_notifications: u64,
}
pub struct TaskRuntime {
    tasks: SharedTasks,
    receiver: UpdateWorker,
    publication: PublicationMonitor,
}
impl TaskRuntime {
    /// All components share the explicitly configured endpoint, credentials and
    /// Redis database. No ambient configuration or memory fallback is used.
    pub fn start(client: Client, agent_name: String) -> Result<Self, StartError> {
        let store = RedisTaskStore::new(client.clone());
        store.ping().map_err(StartError::Store)?;
        let repository = PublishingRepository::new(store, Broker::new(client.clone()), agent_name);
        let publication = repository.monitor();
        let tasks = Arc::new(TaskService::new(repository));
        let receiver = UpdateWorker::start(Broker::new(client), tasks.clone())
            .map_err(StartError::Receiver)?;
        Ok(Self {
            tasks,
            receiver,
            publication,
        })
    }
    pub fn tasks(&self) -> SharedTasks {
        self.tasks.clone()
    }
    /// Observed subsystem state, not proof of application-level readiness.
    pub fn health(&self) -> Health {
        Health {
            receiver: self.receiver.state(),
            publication: self.publication.snapshot(),
            rejected_notifications: self.receiver.rejected_notifications(),
        }
    }
    /// The application must stop accepting task requests before shutdown.
    pub fn shutdown(&mut self) {
        self.receiver.shutdown();
    }
}
impl Drop for TaskRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}
