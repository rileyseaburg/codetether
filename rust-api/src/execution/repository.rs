//! Durable agent-execution storage boundary. These are the PostgreSQL-backed
//! agent bridge records, NOT Redis A2A conversation tasks.
use super::AgentTask;
use crate::timestamp::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    InvalidRecord,
    NotCancelable,
}

/// Implementations must preserve execution IDs and persist writes before
/// returning success. There is intentionally no fallback to A2A task storage.
pub trait Repository {
    fn get(&self, id: &str) -> Result<Option<AgentTask>, Error>;
    fn list(&self) -> Result<Vec<AgentTask>, Error>;
    /// Atomically cancel only pending/assigned executions. Missing => None;
    /// any other current state => NotCancelable. Publish only after commit.
    fn cancel_pending(&self, id: &str, now: &Timestamp) -> Result<Option<AgentTask>, Error>;
}
