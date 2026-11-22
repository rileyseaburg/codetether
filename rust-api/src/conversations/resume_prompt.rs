//! Shared durable prompt and cache step for local and remote resume.
use super::{UserMessage, access::SessionBinding, history, memory::MemoryHistory, message_write};
use crate::{json::Value, redis::Client, timestamp::Timestamp};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Message(message_write::Error),
    Persistence(message_write::CommitError),
}
pub struct Written {
    pub committed: bool,
    pub cache_errors: usize,
}
pub(super) fn persist(
    session: &SessionBinding<'_>,
    message: Option<UserMessage>,
    now: &Timestamp,
    database: &mut impl message_write::Database,
    memory: Option<&MemoryHistory>,
    redis: Option<&Client>,
) -> Result<Written, Error> {
    let Some(message) = message else {
        return Ok(Written {
            committed: false,
            cache_errors: 0,
        });
    };
    let Value::Object(row) = message.database else {
        unreachable!("resume preparation produces an object")
    };
    let write = message_write::prepare(session, &row, now).map_err(Error::Message)?;
    let mut cache_errors = 0;
    write
        .commit(database, || {
            if let Some(memory) = memory
                && memory.append(session, message.cache.clone()).is_err()
            {
                cache_errors += 1;
            }
            if let Some(redis) = redis
                && history::append(redis, session, &message.cache, None, now).is_err()
            {
                cache_errors += 1;
            }
            Ok::<(), ()>(())
        })
        .map_err(Error::Persistence)?;
    Ok(Written {
        committed: true,
        cache_errors,
    })
}
pub(super) fn ids(has_prompt: bool) -> std::io::Result<Option<(String, String)>> {
    if !has_prompt {
        return Ok(None);
    }
    Ok(Some((
        format!("msg_{}", crate::ids::Uuid::generate()?.simple()),
        format!("prt_{}", crate::ids::Uuid::generate()?.simple()),
    )))
}
