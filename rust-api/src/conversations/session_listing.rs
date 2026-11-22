//! Authorized session-list source selection, durable merge, and pagination.
use super::{access::WorkspaceBinding, session_cache, session_merge, session_page, session_read};
use crate::{
    json::{Object, Value},
    redis::Client,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Redis,
    Memory,
    Agent,
    LocalFiles,
    Database,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unavailable;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    Database(session_read::Error),
    Unavailable,
    InvalidSort,
}
pub trait Reader {
    /// Fetch only the authorized workspace. None is a miss; Some(empty) from
    /// the running agent is an authoritative empty list, as in the legacy API.
    fn read(&self, workspace: &WorkspaceBinding) -> Result<Option<Vec<Object>>, Unavailable>;
}
pub struct Inputs<'a> {
    pub redis: Option<&'a Client>,
    pub memory: Option<&'a super::session_memory::MemorySessions>,
    pub agent: Option<&'a dyn Reader>,
    pub local: Option<&'a dyn Reader>,
}
pub struct Page<'a> {
    pub limit: i64,
    pub offset: i64,
    pub query: Option<&'a str>,
}
pub struct Loaded {
    pub response: Value,
    pub degraded: Vec<Source>,
}
impl Inputs<'_> {
    pub fn list(
        &self,
        workspace: &WorkspaceBinding,
        page: Page<'_>,
        database: impl FnOnce(&WorkspaceBinding, usize) -> Result<Value, Unavailable>,
    ) -> Result<Loaded, Error> {
        if !workspace.may_read() {
            return Err(Error::Forbidden);
        }
        let mut degraded = vec![];
        let mut selected = None;
        if let Some(redis) = self.redis {
            match session_cache::read(redis, workspace) {
                Ok(Some(snapshot)) => {
                    selected = Some((snapshot.sessions, "worker_sync", snapshot.synced_at))
                }
                Ok(None) => {}
                Err(_) => degraded.push(Source::Redis),
            }
        }
        if selected.is_none()
            && let Some(memory) = self.memory
        {
            match memory.snapshot(workspace) {
                Ok(Some(rows)) if !rows.is_empty() => {
                    selected = Some((rows, "worker_sync", Value::Null))
                }
                Ok(_) => {}
                Err(_) => degraded.push(Source::Memory),
            }
        }
        for (reader, source, label) in [
            (self.agent, Source::Agent, "agent_api"),
            (self.local, Source::LocalFiles, "local_state"),
        ] {
            if selected.is_some() {
                break;
            }
            if let Some(reader) = reader {
                match reader.read(workspace) {
                    Ok(Some(rows)) if valid(workspace, &rows) => {
                        if !rows.is_empty() || source == Source::Agent {
                            selected = Some((rows, label, Value::Null));
                        }
                    }
                    Ok(None) => {}
                    _ => degraded.push(source),
                }
            }
        }
        let (rows, label, synced_at) = if selected
            .as_ref()
            .is_some_and(|(rows, _, _)| rows.is_empty())
        {
            selected.expect("checked selection")
        } else {
            let persisted = match database(workspace, 500) {
                Ok(value) => Some(
                    session_read::decode(workspace, value)
                        .map_err(Error::Database)?
                        .into_iter()
                        .map(|v| {
                            let Value::Object(row) = v else {
                                unreachable!("session codec returns objects")
                            };
                            row
                        })
                        .collect::<Vec<_>>(),
                ),
                Err(_) => {
                    degraded.push(Source::Database);
                    None
                }
            };
            match (selected, persisted) {
                (Some((rows, label, synced)), Some(persisted)) => {
                    (session_merge::merge(&rows, &persisted), label, synced)
                }
                (Some(selection), None) => selection,
                (None, Some(rows)) => (rows, "database", Value::Null),
                (None, None) => return Err(Error::Unavailable),
            }
        };
        let response =
            session_page::page(&rows, page.limit, page.offset, page.query, label, synced_at)
                .map_err(|_| Error::InvalidSort)?;
        Ok(Loaded { response, degraded })
    }
}
fn valid(workspace: &WorkspaceBinding, rows: &[Object]) -> bool {
    rows.len() <= 4096
        && rows
            .iter()
            .all(|row| session_cache::validate(workspace, row).is_ok())
}
