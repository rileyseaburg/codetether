//! Read-only Redis worker-session snapshots. Merge/pagination is handled above
//! this layer; no TTL or cache contents are changed by a read.
use super::access::WorkspaceBinding;
use crate::{
    json::{self, Object, Value},
    redis::{self, Client, Reply},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    Redis(redis::Error),
    InvalidPayload,
    WrongScope,
}
pub struct Snapshot {
    pub sessions: Vec<Object>,
    pub synced_at: Value,
}
pub fn read(client: &Client, workspace: &WorkspaceBinding) -> Result<Option<Snapshot>, Error> {
    if !workspace.may_read() {
        return Err(Error::Forbidden);
    }
    let key = format!("a2a:agent:workspaces:{}:sessions", workspace.id());
    let raw = match client
        .command(&[b"GET", key.as_bytes()])
        .map_err(Error::Redis)?
    {
        Reply::Bulk(Some(raw)) => raw,
        Reply::Bulk(None) => return Ok(None),
        _ => return Err(Error::InvalidPayload),
    };
    let Value::Object(mut payload) =
        json::parse(std::str::from_utf8(&raw).map_err(|_| Error::InvalidPayload)?)
            .map_err(|_| Error::InvalidPayload)?
    else {
        return Err(Error::InvalidPayload);
    };
    let sessions = match payload.remove("sessions") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(sessions)) if sessions.is_empty() => return Ok(None),
        Some(Value::Array(sessions)) if sessions.len() <= 4096 => sessions,
        _ => return Err(Error::InvalidPayload),
    };
    let sessions = sessions
        .into_iter()
        .map(|session| {
            let Value::Object(session) = session else {
                return Err(Error::InvalidPayload);
            };
            validate(workspace, &session)?;
            Ok(session)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(Snapshot {
        sessions,
        synced_at: payload.remove("updated_at").unwrap_or(Value::Null),
    }))
}

pub(super) fn validate(workspace: &WorkspaceBinding, session: &Object) -> Result<(), Error> {
    if !matches!(session.get("id"),Some(Value::String(id)) if !id.is_empty()) {
        return Err(Error::InvalidPayload);
    }
    for (field, expected) in [
        ("workspace_id", workspace.id()),
        ("codebase_id", workspace.id()),
        ("tenant_id", workspace.tenant_id()),
    ] {
        if let Some(value) = session.get(field).filter(|v| **v != Value::Null)
            && value != &Value::String(expected.into())
        {
            return Err(Error::WrongScope);
        }
    }
    Ok(())
}
