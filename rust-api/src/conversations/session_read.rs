//! Scoped session listing query and record decoding; transport remains external.
use super::{access::WorkspaceBinding, records::SessionRecord};
use crate::json::Value;
pub const SQL: &str = include_str!("../../sql/read_workspace_sessions.sql");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    InvalidLimit,
    Denied,
    InvalidResponse,
    WrongScope,
}
pub fn parameters(workspace: &WorkspaceBinding, limit: usize) -> Result<Vec<Value>, Error> {
    if !workspace.may_read() {
        return Err(Error::Forbidden);
    }
    Ok(vec![
        Value::String(workspace.id().into()),
        Value::String(workspace.tenant_id().into()),
        Value::from(i64::try_from(limit).map_err(|_| Error::InvalidLimit)?),
    ])
}
pub fn decode(workspace: &WorkspaceBinding, response: Value) -> Result<Vec<Value>, Error> {
    if !workspace.may_read() {
        return Err(Error::Forbidden);
    }
    let Value::Object(mut response) = response else {
        return Err(Error::InvalidResponse);
    };
    match response.remove("authorized") {
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => return Err(Error::Denied),
        _ => return Err(Error::InvalidResponse),
    }
    let Some(Value::Array(sessions)) = response.remove("sessions") else {
        return Err(Error::InvalidResponse);
    };
    sessions
        .into_iter()
        .map(|value| {
            let Value::Object(row) = value else {
                return Err(Error::InvalidResponse);
            };
            let record = SessionRecord::from_row(&row).map_err(|_| Error::InvalidResponse)?;
            let scope = record.resource().map_err(|_| Error::InvalidResponse)?;
            if scope.workspace_id != workspace.id()
                || scope
                    .tenant_id
                    .as_ref()
                    .is_some_and(|tenant| tenant != workspace.tenant_id())
            {
                return Err(Error::WrongScope);
            }
            Ok(record.to_value())
        })
        .collect()
}
