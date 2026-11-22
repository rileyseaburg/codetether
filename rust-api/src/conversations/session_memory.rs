//! Bounded process-local session snapshots, partitioned by tenant/workspace.
use super::{access::WorkspaceBinding, session_cache};
use crate::json::{self, Object, Value};
use std::{collections::BTreeMap, sync::Mutex};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Forbidden,
    InvalidSession,
    Capacity,
    Unavailable,
}
struct Entry {
    sessions: Vec<Object>,
    bytes: usize,
}
#[derive(Default)]
struct State {
    entries: BTreeMap<(String, String), Entry>,
    bytes: usize,
}
pub struct MemorySessions {
    state: Mutex<State>,
    max_workspaces: usize,
    max_bytes: usize,
}
impl MemorySessions {
    pub fn new(max_workspaces: usize, max_bytes: usize) -> Result<Self, Error> {
        if max_workspaces == 0
            || max_workspaces > 4096
            || max_bytes == 0
            || max_bytes > 64 * 1024 * 1024
        {
            return Err(Error::Configuration);
        }
        Ok(Self {
            state: Mutex::new(State::default()),
            max_workspaces,
            max_bytes,
        })
    }
    pub fn snapshot(&self, workspace: &WorkspaceBinding) -> Result<Option<Vec<Object>>, Error> {
        if !workspace.may_read() {
            return Err(Error::Forbidden);
        }
        Ok(self
            .state
            .lock()
            .map_err(|_| Error::Unavailable)?
            .entries
            .get(&key(workspace))
            .map(|entry| entry.sessions.clone()))
    }
    /// Replace only after a successful persistence operation. Failed validation
    /// or capacity checks leave the previous snapshot unchanged.
    pub fn replace(&self, workspace: &WorkspaceBinding, sessions: &[Object]) -> Result<(), Error> {
        if !workspace.may_write() {
            return Err(Error::Forbidden);
        }
        if sessions.len() > 4096 {
            return Err(Error::Capacity);
        }
        for row in sessions {
            session_cache::validate(workspace, row).map_err(|_| Error::InvalidSession)?;
        }
        let bytes = json::encode(&Value::Array(
            sessions.iter().cloned().map(Value::Object).collect(),
        ));
        if bytes.len() > 1024 * 1024 || json::parse(&bytes).is_err() {
            return Err(Error::Capacity);
        }
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        let key = key(workspace);
        // Empty snapshots remove stale entries and release capacity. The listing
        // fallback treats an empty memory snapshot as a miss, just like Python.
        if sessions.is_empty() {
            if let Some(old) = state.entries.remove(&key) {
                state.bytes -= old.bytes;
            }
            return Ok(());
        }
        if !state.entries.contains_key(&key) && state.entries.len() >= self.max_workspaces {
            return Err(Error::Capacity);
        }
        let used = state.bytes - state.entries.get(&key).map_or(0, |old| old.bytes);
        if bytes.len() > self.max_bytes.saturating_sub(used) {
            return Err(Error::Capacity);
        }
        state.bytes = used + bytes.len();
        state.entries.insert(
            key,
            Entry {
                sessions: sessions.to_vec(),
                bytes: bytes.len(),
            },
        );
        Ok(())
    }
}
fn key(workspace: &WorkspaceBinding) -> (String, String) {
    (workspace.tenant_id().into(), workspace.id().into())
}
