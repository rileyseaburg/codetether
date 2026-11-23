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
    json::{self, Object, Value},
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
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    let task = create_inner(&mut connection, workspace, prepared, id, now, true)?;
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
    create_inner(connection, workspace, prepared, id, now, false)
}

fn create_inner(
    connection: &mut Session,
    workspace: &WorkspaceBinding,
    prepared: &Prepared,
    id: &str,
    now: &Timestamp,
    reserve_email_run: bool,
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
    let deadline = deadline_seconds(metadata)?;
    let email = if reserve_email_run {
        notification_email(metadata)?
    } else {
        None
    };
    let mut stored_metadata = metadata.clone();
    stored_metadata.remove("initial_run_id");
    let run_id = if deadline.is_some() || email.is_some() {
        let id = crate::ids::Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated();
        stored_metadata.insert("initial_run_id".into(), Value::String(id.clone()));
        Some(id)
    } else {
        None
    };
    let metadata = json::encode(&Value::Object(stored_metadata));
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
    super::knative_cleanup::check_new_work(connection, workspace.tenant_id(), workspace.id())?;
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
    if let Some(run_id) = run_id {
        let seconds = deadline.map(|value| value.to_string());
        one(
            connection,
            include_str!("../../sql/create_submission_run.sql"),
            &[
                Some(&run_id),
                Some(id),
                Some(workspace.tenant_id()),
                Some(&timestamp),
                seconds.as_deref(),
                email,
            ],
        )?
        .ok_or(Error::Unavailable)?;
        if agent == "clone_repo" {
            let timeout = deadline.unwrap_or(604800).to_string();
            one(connection,
                "WITH run AS (UPDATE task_runs SET dispatch_mode='fire_and_forget',task_timeout_seconds=$4::integer WHERE id=$1 AND task_id=$2 AND tenant_id=$3 RETURNING id), task AS (UPDATE tasks SET dispatch_mode='fire_and_forget' WHERE id=$2 AND tenant_id=$3 AND EXISTS(SELECT 1 FROM run) RETURNING id) SELECT to_jsonb(task) FROM task",
                &[Some(&run_id),Some(id),Some(workspace.tenant_id()),Some(&timeout)])?.ok_or(Error::Unavailable)?;
        }
    }
    let task = AgentTask::from_row(&created, now).map_err(|_| Error::Unavailable)?;
    Ok(task)
}

/// Validate at both API and persistence boundaries, including composed callers.
pub(super) fn deadline_seconds(metadata: &Object) -> Result<Option<u32>, Error> {
    match metadata.get("deadline_seconds") {
        None => Ok(None),
        Some(Value::Number(number)) => {
            let seconds = number.as_str().parse::<u32>().map_err(|_| Error::Invalid)?;
            if !(1..=604800).contains(&seconds) {
                return Err(Error::Invalid);
            }
            Ok(Some(seconds))
        }
        _ => Err(Error::Invalid),
    }
}
pub(super) fn notification_email(metadata: &Object) -> Result<Option<&str>, Error> {
    match metadata.get("notify_email") {
        None => Ok(None),
        Some(Value::String(email)) => {
            crate::notifications::email::address(email).map_err(|_| Error::Invalid)?;
            Ok(Some(email))
        }
        _ => Err(Error::Invalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn submission_email_uses_delivery_validation() {
        assert_eq!(notification_email(&Object::new()), Ok(None));
        let valid = Object::from([(
            "notify_email".into(),
            Value::String("user+tag@example.test".into()),
        )]);
        assert_eq!(
            notification_email(&valid),
            Ok(Some("user+tag@example.test"))
        );
        for raw in [
            r#""""#,
            r#""missing-at""#,
            r#""bad\r\naddress@example.test""#,
            "null",
            "17",
            "true",
        ] {
            let value = json::parse(raw).unwrap();
            assert_eq!(
                notification_email(&Object::from([("notify_email".into(), value)])),
                Err(Error::Invalid)
            );
        }
    }
    #[test]
    fn deadlines_are_bounded_integral_durations() {
        assert_eq!(deadline_seconds(&Object::new()), Ok(None));
        for value in [1_u64, 604800] {
            assert_eq!(
                deadline_seconds(&Object::from([("deadline_seconds".into(), value.into())])),
                Ok(Some(value as u32))
            );
        }
        for raw in ["0", "-1", "604801", "1.5", "null", "true", "\"30\""] {
            assert_eq!(
                deadline_seconds(&Object::from([(
                    "deadline_seconds".into(),
                    json::parse(raw).unwrap()
                )])),
                Err(Error::Invalid)
            );
        }
    }
}
