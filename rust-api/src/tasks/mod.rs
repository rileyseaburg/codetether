//! Task lifecycle operations with explicit durable repository ownership.
mod change;
mod codec;
pub mod publishing;
mod redis_store;
pub mod runtime;
mod service;
pub mod update_worker;
pub mod updates;
use crate::{
    protocol::models::{OperationalStatus, Task},
    timestamp::Timestamp,
};
pub use change::Change;
pub use redis_store::RedisTaskStore;
pub use service::{Reconciliation, StatusEvent, Subscription, TaskService};

/// Repository failures do not expose stored task payloads or credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Redis(crate::redis::Error),
    InvalidRecord,
    Conflict,
    NotCancelable,
    SubscriberLimit,
}
impl From<crate::redis::Error> for Error {
    fn from(error: crate::redis::Error) -> Self {
        Self::Redis(error)
    }
}

/// Implementations commit changes atomically before returning the stored result.
/// There is intentionally no default in-memory implementation.
pub trait Repository: Send + Sync {
    fn insert(&self, task: &Task) -> Result<Task, Error>;
    fn get(&self, id: &str) -> Result<Option<Task>, Error>;
    fn list(&self, status: Option<OperationalStatus>) -> Result<Vec<Task>, Error>;
    fn change(&self, id: &str, change: &Change, now: &Timestamp) -> Result<Option<Task>, Error>;
    fn delete(&self, id: &str) -> Result<bool, Error>;
}
