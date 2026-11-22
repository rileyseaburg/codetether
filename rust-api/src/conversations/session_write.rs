//! Prepare canonical session persistence within an authorized workspace. Worker
//! assignment checks remain required before accepting a worker's session list.
use super::access::WorkspaceBinding;
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const WORKER_SQL: &str = include_str!("../../sql/upsert_worker_session.sql");
pub const SQL: &str = include_str!("../../sql/upsert_session.sql");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    InvalidIdentifier,
    WrongScope,
    InvalidTimestamp,
}
pub struct Write {
    parameters: Vec<Value>,
    sql: &'static str,
}
pub trait Database {
    /// Return IDs only after commit is confirmed. Report an uncertain commit
    /// explicitly and never retry the write inside this adapter.
    fn commit_session(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, super::message_write::CommitError>;
}
impl Write {
    pub fn commit(
        self,
        database: &mut impl Database,
    ) -> Result<(), super::message_write::CommitError> {
        use super::message_write::CommitError;
        let rows = database.commit_session(self.sql, &self.parameters)?;
        match rows.as_slice() {
            [] => Err(CommitError::Denied),
            [id] if self.parameters.first() == Some(&Value::String(id.clone())) => Ok(()),
            _ => Err(CommitError::InvalidResult),
        }
    }
    pub fn sql(&self) -> &'static str {
        self.sql
    }
    pub(super) fn for_worker(mut self, worker: &str) -> Self {
        self.sql = WORKER_SQL;
        self.parameters.push(Value::String(worker.into()));
        self
    }
    pub fn parameters(&self) -> &[Value] {
        &self.parameters
    }
}
pub fn prepare(
    workspace: &WorkspaceBinding,
    session: &Object,
    now: &Timestamp,
) -> Result<Write, Error> {
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    let Some(Value::String(id)) = session.get("id") else {
        return Err(Error::InvalidIdentifier);
    };
    if id.is_empty() {
        return Err(Error::InvalidIdentifier);
    }
    for (key, expected) in [
        ("workspace_id", workspace.id()),
        ("tenant_id", workspace.tenant_id()),
    ] {
        if let Some(value) = session.get(key).filter(|v| **v != Value::Null)
            && value != &Value::String(expected.into())
        {
            return Err(Error::WrongScope);
        }
    }
    let timestamp = |key| -> Result<Value, Error> {
        let time = match session.get(key) {
            None | Some(Value::Null) => now.clone(),
            Some(v) => Timestamp::from_value(v).map_err(|_| Error::InvalidTimestamp)?,
        };
        Ok(Value::String(time.isoformat()))
    };
    let field = |key| session.get(key).cloned().unwrap_or(Value::Null);
    Ok(Write {
        sql: SQL,
        parameters: vec![
            Value::String(id.clone()),
            Value::String(workspace.id().into()),
            field("project_id"),
            field("directory"),
            field("title"),
            field("version"),
            Value::String(json::encode(
                &session
                    .get("summary")
                    .cloned()
                    .unwrap_or(Value::Object(Object::new())),
            )),
            timestamp("created_at")?,
            timestamp("updated_at")?,
            Value::String(workspace.tenant_id().into()),
        ],
    })
}
