//! Resolve resume routing from authoritative workspace/session state.
use super::access::SessionBinding;
use crate::json::{Object, Value};
pub const SQL: &str = include_str!("../../sql/read_resume_target.sql");
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Remote { worker_id: String },
    Local { port: u16 },
    Start,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    NotFound,
    WrongScope,
    ChangedWorkspace,
    InvalidResponse,
    Unavailable,
}
pub trait Database {
    fn read_resume_target(&self, sql: &str, parameters: &[Value]) -> Result<Vec<Object>, Error>;
}
pub fn resolve(session: &SessionBinding<'_>, database: &impl Database) -> Result<Target, Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    let rows = database.read_resume_target(
        SQL,
        &[
            Value::String(session.id().into()),
            Value::String(session.workspace().id().into()),
            Value::String(session.workspace().tenant_id().into()),
        ],
    )?;
    match rows.as_slice() {
        [] => Err(Error::NotFound),
        [row] => decode(session, row),
        _ => Err(Error::InvalidResponse),
    }
}
pub fn decode(session: &SessionBinding<'_>, row: &Object) -> Result<Target, Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    if row.get("workspace_id") != Some(&Value::String(session.workspace().id().into()))
        || row.get("tenant_id") != Some(&Value::String(session.workspace().tenant_id().into()))
    {
        return Err(Error::WrongScope);
    }
    if row.get("path") != Some(&Value::String(session.workspace().path().into())) {
        return Err(Error::ChangedWorkspace);
    }
    match row.get("worker_id") {
        Some(Value::String(worker)) if !worker.is_empty() => {
            if row.get("worker_tenant_id")
                != Some(&Value::String(session.workspace().tenant_id().into()))
            {
                return Err(Error::WrongScope);
            }
            return Ok(Target::Remote {
                worker_id: worker.clone(),
            });
        }
        Some(Value::Null) => {}
        Some(Value::String(worker)) if worker.is_empty() => {}
        _ => return Err(Error::InvalidResponse),
    }
    match row.get("agent_port") {
        Some(Value::Null) => Ok(Target::Start),
        Some(Value::Number(port)) => match port.as_str().parse::<u16>() {
            Ok(0) => Ok(Target::Start),
            Ok(port) => Ok(Target::Local { port }),
            Err(_) => Err(Error::InvalidResponse),
        },
        _ => Err(Error::InvalidResponse),
    }
}
