//! Deliver a committed resume task through the existing scoped worker registry.
use super::access::{SessionBinding, WorkspaceBinding};
use crate::{
    execution::{AgentTask, Status},
    json::{Object, Value},
    workers::{self, ConnectedRegistry, Profile, ScopeError, Task},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    WrongScope,
    InvalidTask,
    Profile(ScopeError),
    Delivery(workers::Error),
}
pub type ProfileLookup<'a> = dyn Fn(&str, &str) -> Result<Option<Profile>, ScopeError> + 'a;
pub type OwnershipLookup<'a> = dyn Fn(&str, &str, &str) -> Result<bool, ()> + 'a;
pub struct Notifier<'a> {
    pub registry: &'a ConnectedRegistry,
    pub profiles: &'a ProfileLookup<'a>,
    pub owns: &'a OwnershipLookup<'a>,
}
impl Notifier<'_> {
    /// Call only after the task commit. The returned IDs represent queued SSE
    /// delivery, never acknowledgement or successful task execution.
    pub fn publish(
        &self,
        session: &SessionBinding<'_>,
        task: &AgentTask,
    ) -> Result<Vec<String>, Error> {
        if !session.may_write() {
            return Err(Error::Forbidden);
        }
        if task.status() != Status::Pending {
            return Err(Error::InvalidTask);
        }
        let value = task.notification_value();
        let Value::Object(row) = &value else {
            return Err(Error::InvalidTask);
        };
        let Some(Value::Object(metadata)) = row.get("metadata") else {
            return Err(Error::InvalidTask);
        };
        if text(row, "codebase_id")? != Some(session.workspace().id())
            || text(metadata, "resume_session_id")? != Some(session.id())
        {
            return Err(Error::WrongScope);
        }
        self.publish_task(session.workspace(), task)
    }

    /// Notify eligible workspace owners after a task has durably committed.
    pub fn publish_task(
        &self,
        workspace: &WorkspaceBinding,
        task: &AgentTask,
    ) -> Result<Vec<String>, Error> {
        if !workspace.may_write() {
            return Err(Error::Forbidden);
        }
        if task.status() != Status::Pending {
            return Err(Error::InvalidTask);
        }
        let value = task.notification_value();
        let Value::Object(row) = &value else {
            return Err(Error::InvalidTask);
        };
        let Some(Value::Object(metadata)) = row.get("metadata") else {
            return Err(Error::InvalidTask);
        };
        if text(row, "codebase_id")? != Some(workspace.id()) {
            return Err(Error::WrongScope);
        }
        let required = match metadata.get("required_capabilities") {
            None | Some(Value::Null) => vec![],
            Some(Value::Array(values)) => values
                .iter()
                .map(|v| match v {
                    Value::String(s) => Ok(s.clone()),
                    _ => Err(Error::InvalidTask),
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(Error::InvalidTask),
        };
        let target = Task {
            codebase_id: Some(workspace.id()),
            target_agent: text(row, "target_agent_name")?,
            target_worker: text(metadata, "target_worker_id")?,
            agent_type: text(row, "agent_type")?,
            required_capabilities: &required,
        };
        let scoped = workers::scope_task(&value, workspace.tenant_id(), self.profiles)
            .map_err(Error::Profile)?;
        self.registry
            .notify_owned(&target, &scoped, self.owns)
            .map_err(Error::Delivery)
    }
}
fn text<'a>(row: &'a Object, key: &str) -> Result<Option<&'a str>, Error> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        _ => Err(Error::InvalidTask),
    }
}
