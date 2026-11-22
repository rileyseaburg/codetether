//! Authorized session-detail fallback: running agent, local file, durable row.
use super::{
    access::SessionBinding,
    local_agent::{self, LocalAgent},
    local_files, session_read,
};
use crate::json::Value;
pub const SQL: &str = include_str!("../../sql/read_session.sql");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Agent,
    LocalFiles,
    Database,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    Database(session_read::Error),
    Unavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatabaseUnavailable;
pub struct Loaded {
    pub response: Value,
    pub source: Source,
    pub degraded: Vec<Source>,
}
pub struct Inputs<'a> {
    pub agent: Option<&'a LocalAgent>,
    pub read_local_files: bool,
}
pub fn parameters(session: &SessionBinding<'_>) -> Result<Vec<Value>, Error> {
    if !session.may_read() {
        return Err(Error::Forbidden);
    }
    Ok(vec![
        Value::String(session.workspace().id().into()),
        Value::String(session.workspace().tenant_id().into()),
        Value::String(session.id().into()),
    ])
}
pub fn decode(session: &SessionBinding<'_>, response: Value) -> Result<Option<Value>, Error> {
    if !session.may_read() {
        return Err(Error::Forbidden);
    }
    let mut rows = session_read::decode(session.workspace(), response).map_err(Error::Database)?;
    if rows.len() > 1 {
        return Err(Error::Database(session_read::Error::InvalidResponse));
    }
    let row = rows.pop();
    if let Some(Value::Object(row)) = &row
        && row.get("id") != Some(&Value::String(session.id().into()))
    {
        return Err(Error::Database(session_read::Error::WrongScope));
    }
    Ok(row)
}
impl Inputs<'_> {
    pub fn read(
        &self,
        session: &SessionBinding<'_>,
        database: impl FnOnce(&SessionBinding<'_>) -> Result<Value, DatabaseUnavailable>,
    ) -> Result<Option<Loaded>, Error> {
        if !session.may_read() {
            return Err(Error::Forbidden);
        }
        let mut degraded = vec![];
        if let Some(agent) = self.agent {
            match agent.details(session) {
                Ok(row) => {
                    return Ok(Some(Loaded {
                        response: Value::Object(row),
                        source: Source::Agent,
                        degraded,
                    }));
                }
                Err(local_agent::Error::Status(404)) => {}
                Err(_) => degraded.push(Source::Agent),
            }
        }
        if self.read_local_files {
            match local_files::details(session) {
                Ok(Some(row)) if !row.is_empty() => {
                    return Ok(Some(Loaded {
                        response: Value::Object(row),
                        source: Source::LocalFiles,
                        degraded,
                    }));
                }
                Ok(_) => {}
                Err(_) => degraded.push(Source::LocalFiles),
            }
        }
        let response = database(session).map_err(|_| Error::Unavailable)?;
        Ok(decode(session, response)?.map(|response| Loaded {
            response,
            source: Source::Database,
            degraded,
        }))
    }
}
