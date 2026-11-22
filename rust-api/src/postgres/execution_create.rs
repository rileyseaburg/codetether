//! Creation-only task persistence under an authorized workspace binding.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    conversations::access::WorkspaceBinding,
    dispatch::Prepared,
    execution::{AgentTask, store::Publisher},
    json::{self, Value},
    timestamp::Timestamp,
};
pub struct Created<E> {
    pub task: AgentTask,
    pub publication: Result<(), E>,
}
/// Caller authorizes task creation and supplies a stable generated ID before
/// invoking this operation, so an unknown commit can be reconciled by that ID.
pub fn create<P: Publisher>(
    config: &Config,
    workspace: &WorkspaceBinding,
    prepared: &Prepared,
    id: &str,
    now: &Timestamp,
    publisher: &P,
) -> Result<Created<P::Error>, Error> {
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let task = create_in_transaction(&mut connection, workspace, prepared, id, now)?;
    command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    drop(connection);
    Ok(Created {
        publication: publisher.publish(&task),
        task,
    })
}

/// Internal composition point: the caller owns commit, rollback and publication.
pub(super) fn create_in_transaction(
    connection: &mut Session,
    workspace: &WorkspaceBinding,
    prepared: &Prepared,
    id: &str,
    now: &Timestamp,
) -> Result<AgentTask, Error> {
    if !workspace.may_write() {
        return Err(Error::Forbidden);
    }
    if id.is_empty()
        || id.len() > 1024
        || id.contains('\0')
        || prepared.arguments.get("codebase_id") != Some(&Value::String(workspace.id().into()))
    {
        return Err(Error::Invalid);
    }
    let task = AgentTask::from_prepared(prepared, id, now, |candidate| candidate == workspace.id())
        .map_err(|_| Error::Invalid)?;
    let row = task.database_values(now);
    let text = |key: &str| match row.get(key) {
        Some(Value::String(value)) => Ok(value.as_str()),
        _ => Err(Error::Invalid),
    };
    let title = text("title")?;
    let prompt = text("prompt")?;
    let agent = text("agent_type")?;
    if title.is_empty()
        || title.len() > 1024
        || prompt.is_empty()
        || prompt.len() > 512 * 1024
        || agent.is_empty()
        || agent.len() > 256
    {
        return Err(Error::Invalid);
    }
    let Some(Value::Number(priority)) = row.get("priority") else {
        return Err(Error::Invalid);
    };
    let priority = priority
        .as_str()
        .parse::<i32>()
        .map_err(|_| Error::Invalid)?
        .to_string();
    let Some(Value::Object(metadata)) = row.get("metadata") else {
        return Err(Error::Invalid);
    };
    if metadata
        .get("tenant_id")
        .is_some_and(|value| value != &Value::String(workspace.tenant_id().into()))
    {
        return Err(Error::Forbidden);
    }
    let metadata = json::encode(&Value::Object(metadata.clone()));
    if metadata.len() > 256 * 1024 {
        return Err(Error::Invalid);
    }
    one(
        connection,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",
        &[
            Some(workspace.id()),
            Some(workspace.tenant_id()),
            Some(workspace.path()),
        ],
    )?
    .ok_or(Error::Forbidden)?;
    let timestamp = now.isoformat();
    let created = one(
        connection,
        include_str!("../../sql/create_execution.sql"),
        &[
            Some(id),
            Some(workspace.id()),
            Some(workspace.tenant_id()),
            Some(title),
            Some(prompt),
            Some(agent),
            Some(&priority),
            Some(&metadata),
            Some(&timestamp),
        ],
    )?
    .ok_or(Error::Conflict)?;
    let task = AgentTask::from_row(&created, now).map_err(|_| Error::Unavailable)?;
    Ok(task)
}
