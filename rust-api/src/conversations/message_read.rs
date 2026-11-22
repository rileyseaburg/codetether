//! Parameterized history query and result decoding. Database transport is external.
use super::{access::SessionBinding, records::MessageRecord};
use crate::json::{Object, Value};
pub const READ_SQL: &str = include_str!("../../sql/read_session_messages.sql");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    InvalidLimit,
    Denied,
    InvalidResponse,
    WrongSession,
}
pub fn parameters(session: &SessionBinding<'_>, limit: usize) -> Result<Vec<Value>, Error> {
    if !session.may_read() {
        return Err(Error::Forbidden);
    }
    let limit = i64::try_from(limit).map_err(|_| Error::InvalidLimit)?;
    Ok(vec![
        Value::String(session.id().into()),
        Value::String(session.workspace().id().into()),
        Value::String(session.workspace().tenant_id().into()),
        Value::from(limit),
    ])
}
/// No rows are released when the query reports missing/currently denied ownership.
pub fn decode(session: &SessionBinding<'_>, response: Value) -> Result<Vec<Object>, Error> {
    if !session.may_read() {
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
    let Some(Value::Array(messages)) = response.remove("messages") else {
        return Err(Error::InvalidResponse);
    };
    messages
        .into_iter()
        .map(|value| {
            let Value::Object(row) = value else {
                return Err(Error::InvalidResponse);
            };
            let record = MessageRecord::from_row(&row).map_err(|_| Error::InvalidResponse)?;
            if record.fields().get("session_id") != Some(&Value::String(session.id().into())) {
                return Err(Error::WrongSession);
            }
            Ok(record.fields().clone())
        })
        .collect()
}
