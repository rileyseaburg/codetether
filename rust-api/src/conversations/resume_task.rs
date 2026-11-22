//! Creation-only durable task writes for an authorized remote session resume.
use super::{access::SessionBinding, message_write::CommitError};
use crate::{
    dispatch::Prepared,
    execution::AgentTask,
    json::{self, Value},
    timestamp::Timestamp,
};
pub const SQL: &str = include_str!("../../sql/create_resume_task.sql");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    WrongScope,
    InvalidTask,
}
pub trait Database {
    /// Return IDs only after commit confirmation; never retry an uncertain write.
    fn commit_resume_task(
        &mut self,
        sql: &str,
        parameters: &[Value],
    ) -> Result<Vec<String>, CommitError>;
}
pub struct Write {
    task: AgentTask,
    parameters: Vec<Value>,
}
pub struct Created<E> {
    pub task: AgentTask,
    pub publication: Result<(), E>,
}
pub fn prepare(
    session: &SessionBinding<'_>,
    prepared: &Prepared,
    id: &str,
    now: &Timestamp,
) -> Result<Write, Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    if prepared.arguments.get("codebase_id")
        != Some(&Value::String(session.workspace().id().into()))
    {
        return Err(Error::WrongScope);
    }
    let Some(Value::Object(metadata)) = prepared.arguments.get("metadata") else {
        return Err(Error::InvalidTask);
    };
    if metadata.get("resume_session_id") != Some(&Value::String(session.id().into())) {
        return Err(Error::WrongScope);
    }
    if metadata
        .get("tenant_id")
        .is_some_and(|v| v != &Value::String(session.workspace().tenant_id().into()))
    {
        return Err(Error::WrongScope);
    }
    let task = AgentTask::from_prepared(prepared, id, now, |workspace| {
        workspace == session.workspace().id()
    })
    .map_err(|_| Error::InvalidTask)?;
    let row = task.database_values(now);
    let mut parameters = vec![
        Value::String(id.into()),
        Value::String(session.id().into()),
        Value::String(session.workspace().id().into()),
        Value::String(session.workspace().tenant_id().into()),
    ];
    for key in ["title", "prompt", "agent_type", "priority"] {
        parameters.push(row.get(key).cloned().ok_or(Error::InvalidTask)?);
    }
    parameters.push(Value::String(json::encode(&row["metadata"])));
    parameters.push(Value::String(now.isoformat()));
    Ok(Write { task, parameters })
}
impl Write {
    pub fn parameters(&self) -> &[Value] {
        &self.parameters
    }
    pub fn commit<E>(
        self,
        database: &mut impl Database,
        publish: impl FnOnce(&AgentTask) -> Result<(), E>,
    ) -> Result<Created<E>, CommitError> {
        let rows = database.commit_resume_task(SQL, &self.parameters)?;
        match rows.as_slice() {
            [] => Err(CommitError::Denied),
            [id] if id == self.task.id() => {
                let publication = publish(&self.task);
                Ok(Created {
                    task: self.task,
                    publication,
                })
            }
            _ => Err(CommitError::InvalidResult),
        }
    }
}
