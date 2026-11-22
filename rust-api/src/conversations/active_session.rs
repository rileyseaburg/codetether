//! Durable active-session update, performed after successful agent resume.
use super::{access::SessionBinding, message_write::CommitError};
use crate::json::Value;
pub const SQL: &str = include_str!("../../sql/activate_session.sql");
pub trait Database {
    /// Return workspace IDs only after COMMIT is confirmed. Never retry an
    /// uncertain commit inside this adapter.
    fn commit_active_session(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, CommitError>;
}
pub fn activate(
    session: &SessionBinding<'_>,
    database: &mut impl Database,
) -> Result<(), CommitError> {
    if !session.may_write() {
        return Err(CommitError::Denied);
    }
    let rows = database.commit_active_session(
        SQL,
        &[
            Value::String(session.id().into()),
            Value::String(session.workspace().id().into()),
            Value::String(session.workspace().tenant_id().into()),
        ],
    )?;
    match rows.as_slice() {
        [] => Err(CommitError::Denied),
        [id] if id == session.workspace().id() => Ok(()),
        _ => Err(CommitError::InvalidResult),
    }
}
