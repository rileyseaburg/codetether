//! Worker session-list persistence and Redis publication. An absent session in
//! the snapshot is not deleted from durable storage, matching the Python path.
use super::{message_write::CommitError, session_write, worker_sync::WorkspacePermit};
use crate::{
    json::{self, Object, Value},
    redis::{self, Client, Reply},
    timestamp::Timestamp,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Limit,
    InvalidSession(session_write::Error),
    Persistence {
        committed: usize,
        error: CommitError,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheError {
    Redis(redis::Error),
    InvalidReply,
}
pub struct Caches<'a> {
    pub redis: Option<&'a Client>,
    pub memory: Option<&'a super::session_memory::MemorySessions>,
}
pub struct Synced {
    pub memory: Option<Result<(), super::session_memory::Error>>,
    pub committed: usize,
    pub cache: Option<Result<(), CacheError>>,
}
pub fn run(
    permit: &WorkspacePermit<'_>,
    sessions: &[Object],
    now: &Timestamp,
    database: &mut impl session_write::Database,
    caches: Caches<'_>,
) -> Result<Synced, Error> {
    if sessions.len() > 4096 {
        return Err(Error::Limit);
    }
    let payload = json::encode(&Value::Object(Object::from([
        ("worker_id".into(), Value::String(permit.worker_id().into())),
        ("updated_at".into(), Value::String(now.isoformat())),
        (
            "sessions".into(),
            Value::Array(sessions.iter().cloned().map(Value::Object).collect()),
        ),
    ])));
    if payload.len() > 1024 * 1024 || json::parse(&payload).is_err() {
        return Err(Error::Limit);
    }
    let plans = sessions
        .iter()
        .map(|s| {
            permit
                .prepare_session(s, now)
                .map_err(Error::InvalidSession)
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (committed, plan) in plans.into_iter().enumerate() {
        plan.commit(database)
            .map_err(|error| Error::Persistence { committed, error })?;
    }
    let memory = caches
        .memory
        .map(|memory| memory.replace(permit.workspace(), sessions));
    let cache = caches.redis.map(|client| {
        let key = format!("a2a:agent:workspaces:{}:sessions", permit.workspace_id());
        match client
            .command(&[b"SET", key.as_bytes(), payload.as_bytes()])
            .map_err(CacheError::Redis)?
        {
            Reply::Simple(reply) if reply == b"OK" => Ok(()),
            _ => Err(CacheError::InvalidReply),
        }
    });
    Ok(Synced {
        memory,
        committed: sessions.len(),
        cache,
    })
}
