//! Authorized history fallback order, preserving the legacy source precedence.
use super::{access::SessionBinding, history, local_agent::LocalAgent, local_files};
use crate::{
    json::{Object, Value},
    redis::Client,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Authorization,
    Redis,
    Memory,
    Agent,
    LocalFiles,
    Database,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatabaseUnavailable;
pub struct Loaded {
    pub response: Value,
    /// Redacted source failures for logs/health reporting, never raw histories.
    pub degraded: Vec<Source>,
}
pub struct Inputs<'a> {
    pub redis: Option<&'a Client>,
    /// The cache resolves tenant, workspace, and session from the verified binding.
    pub memory: Option<&'a super::memory::MemoryHistory>,
    /// Resolved from the authorized workspace's running-agent registry.
    pub agent: Option<&'a LocalAgent>,
    pub read_local_files: bool,
}
impl Inputs<'_> {
    pub fn read(
        &self,
        session: &SessionBinding<'_>,
        limit: usize,
        database: impl FnOnce(&SessionBinding<'_>, usize) -> Result<Vec<Object>, DatabaseUnavailable>,
    ) -> Result<Loaded, Vec<Source>> {
        if !session.may_read() {
            return Err(vec![Source::Authorization]);
        }
        let mut degraded = vec![];
        if let Some(redis) = self.redis {
            match history::cached(redis, session, limit) {
                Ok(Some(response)) => return Ok(Loaded { response, degraded }),
                Ok(None) => {}
                Err(_) => degraded.push(Source::Redis),
            }
        }
        if let Some(memory) = self.memory {
            match memory.snapshot(session) {
                Ok(Some(messages)) if !messages.is_empty() => {
                    return Ok(Loaded {
                        response: response(
                            session.id(),
                            messages.into_iter().take(limit).collect(),
                            Some("worker_sync"),
                        ),
                        degraded,
                    });
                }
                Ok(_) => {}
                Err(_) => degraded.push(Source::Memory),
            }
        }
        if let Some(agent) = self.agent {
            match agent.history(session, limit) {
                // Unlike cache/file misses, a successful empty agent response
                // is authoritative in the legacy endpoint and stops fallback.
                Ok(messages) => {
                    return Ok(Loaded {
                        response: response(session.id(), messages, None),
                        degraded,
                    });
                }
                Err(_) => degraded.push(Source::Agent),
            }
        }
        if self.read_local_files {
            match local_files::history(session) {
                Ok(Some(messages)) => {
                    return Ok(Loaded {
                        response: response(
                            session.id(),
                            messages.into_iter().take(limit).collect(),
                            Some("local_state"),
                        ),
                        degraded,
                    });
                }
                Ok(None) => {}
                Err(_) => degraded.push(Source::LocalFiles),
            }
        }
        match database(session, limit) {
            Ok(rows) => match history::database(session, &rows) {
                Ok(Some(response)) => Ok(Loaded { response, degraded }),
                Ok(None) => Ok(Loaded {
                    response: response(session.id(), vec![], Some("local_state")),
                    degraded,
                }),
                Err(_) => {
                    degraded.push(Source::Database);
                    Err(degraded)
                }
            },
            Err(_) => {
                degraded.push(Source::Database);
                Err(degraded)
            }
        }
    }
}
fn response(id: &str, messages: Vec<Value>, source: Option<&str>) -> Value {
    let mut fields = Object::from([
        ("messages".into(), Value::Array(messages)),
        ("session_id".into(), Value::String(id.into())),
    ]);
    if let Some(source) = source {
        fields.insert("source".into(), Value::String(source.into()));
    }
    Value::Object(fields)
}
