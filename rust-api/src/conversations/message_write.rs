//! Parameterized message persistence plan. Execution belongs to the database
//! adapter; zero returned rows is denial, never a successful cache update.
use super::access::SessionBinding;
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const UPSERT_SQL: &str = include_str!("../../sql/upsert_session_message.sql");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    WrongSession,
    InvalidIdentifier,
    InvalidTimestamp,
}
/// Contains conversation content. Intentionally no Debug implementation.
pub struct Write {
    pub parameters: Vec<Value>,
}
pub fn prepare(
    session: &SessionBinding<'_>,
    message: &Object,
    now: &Timestamp,
) -> Result<Write, Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    let id = match message.get("id") {
        Some(Value::String(id)) if !id.is_empty() => id,
        _ => return Err(Error::InvalidIdentifier),
    };
    if message.get("session_id") != Some(&Value::String(session.id().into())) {
        return Err(Error::WrongSession);
    }
    let created = match message.get("created_at") {
        None | Some(Value::Null) => now.clone(),
        Some(value) => Timestamp::from_value(value).map_err(|_| Error::InvalidTimestamp)?,
    };
    let field = |key: &str| message.get(key).cloned().unwrap_or(Value::Null);
    let tokens = message
        .get("tokens")
        .cloned()
        .unwrap_or(Value::Object(Object::new()));
    let tools = message
        .get("tool_calls")
        .cloned()
        .unwrap_or(Value::Array(vec![]));
    Ok(Write {
        parameters: vec![
            Value::String(id.clone()),
            Value::String(session.id().into()),
            field("role"),
            field("content"),
            field("model"),
            field("cost"),
            Value::String(json::encode(&tokens)),
            Value::String(json::encode(&tools)),
            Value::String(created.isoformat()),
            Value::String(session.workspace().id().into()),
            Value::String(session.workspace().tenant_id().into()),
        ],
    })
}
