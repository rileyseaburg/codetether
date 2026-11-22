//! Bounded process-local worker history. Authoritative history remains in storage.
use super::{access::SessionBinding, history::check_message};
use crate::json::{self, Value};
use std::{collections::BTreeMap, sync::Mutex};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Forbidden,
    InvalidHistory,
    Capacity,
    Unavailable,
}
type Key = (String, String, String);
struct Entry {
    messages: Vec<Value>,
    bytes: usize,
}
struct State {
    entries: BTreeMap<Key, Entry>,
    bytes: usize,
}
pub struct MemoryHistory {
    state: Mutex<State>,
    max_sessions: usize,
    max_bytes: usize,
}
impl MemoryHistory {
    pub fn new(max_sessions: usize, max_bytes: usize) -> Result<Self, Error> {
        if max_sessions == 0
            || max_sessions > 4096
            || max_bytes == 0
            || max_bytes > 64 * 1024 * 1024
        {
            return Err(Error::Configuration);
        }
        Ok(Self {
            state: Mutex::new(State {
                entries: BTreeMap::new(),
                bytes: 0,
            }),
            max_sessions,
            max_bytes,
        })
    }
    pub fn snapshot(&self, session: &SessionBinding<'_>) -> Result<Option<Vec<Value>>, Error> {
        if !session.may_read() {
            return Err(Error::Forbidden);
        }
        Ok(self
            .state
            .lock()
            .map_err(|_| Error::Unavailable)?
            .entries
            .get(&key(session))
            .map(|entry| entry.messages.clone()))
    }
    /// Apply an already-authorized worker sync. Rejection leaves prior data intact.
    pub fn replace(&self, session: &SessionBinding<'_>, messages: Vec<Value>) -> Result<(), Error> {
        if !session.may_write() {
            return Err(Error::Forbidden);
        }
        validate(session, &messages)?;
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        self.commit(&mut state, key(session), messages)
    }
    pub fn append(&self, session: &SessionBinding<'_>, message: Value) -> Result<(), Error> {
        if !session.may_write() {
            return Err(Error::Forbidden);
        }
        validate(session, std::slice::from_ref(&message))?;
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        let key = key(session);
        let mut messages = state
            .entries
            .get(&key)
            .map(|entry| entry.messages.clone())
            .unwrap_or_default();
        messages.push(message);
        self.commit(&mut state, key, messages)
    }
    pub fn remove(&self, session: &SessionBinding<'_>) -> Result<(), Error> {
        if !session.may_write() {
            return Err(Error::Forbidden);
        }
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if let Some(entry) = state.entries.remove(&key(session)) {
            state.bytes -= entry.bytes;
        }
        Ok(())
    }
    fn commit(&self, state: &mut State, key: Key, messages: Vec<Value>) -> Result<(), Error> {
        if !state.entries.contains_key(&key) && state.entries.len() >= self.max_sessions {
            return Err(Error::Capacity);
        }
        let candidate = json::encode(&Value::Array(messages.clone()));
        // Same per-document limits as the shared history cache.
        if candidate.len() > 1024 * 1024 || json::parse(&candidate).is_err() {
            return Err(Error::Capacity);
        }
        let used = state.bytes - state.entries.get(&key).map_or(0, |entry| entry.bytes);
        if candidate.len() > self.max_bytes.saturating_sub(used) {
            return Err(Error::Capacity);
        }
        state.bytes = used + candidate.len();
        state.entries.insert(
            key,
            Entry {
                messages,
                bytes: candidate.len(),
            },
        );
        Ok(())
    }
}
fn key(session: &SessionBinding<'_>) -> Key {
    (
        session.workspace().tenant_id().into(),
        session.workspace().id().into(),
        session.id().into(),
    )
}
fn validate(session: &SessionBinding<'_>, messages: &[Value]) -> Result<(), Error> {
    for message in messages {
        check_message(message, session.id()).map_err(|_| Error::InvalidHistory)?;
    }
    Ok(())
}
