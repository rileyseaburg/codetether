//! Remote resume: optional prompt, durable pending task, then publication.
use super::{
    MessageIds, Resume, access::SessionBinding, memory::MemoryHistory, message_write,
    resume_prompt, resume_task,
};
use crate::{
    execution::AgentTask,
    json::{Object, Value},
    redis::Client,
    routing::Config,
    timestamp::Timestamp,
};
pub struct Services<'a, D> {
    pub database: &'a mut D,
    pub memory: Option<&'a MemoryHistory>,
    pub redis: Option<&'a Client>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    WrongScope,
    EntropyUnavailable,
    Preparation(super::Error),
    TaskPreparation(resume_task::Error),
    Prompt(resume_prompt::Error),
    TaskCommit(message_write::CommitError),
}
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub error: Error,
    pub prompt_committed: bool,
    pub cache_errors: usize,
    pub task_id: Option<String>,
}
pub struct Completed<E> {
    pub response: Value,
    pub prompt_committed: bool,
    pub cache_errors: usize,
    pub publication: Result<(), E>,
}
pub fn run<E>(
    session: &SessionBinding<'_>,
    request: Resume<'_>,
    config: &Config,
    now: &Timestamp,
    services: Services<'_, impl message_write::Database + resume_task::Database>,
    publish: impl FnOnce(&AgentTask) -> Result<(), E>,
) -> Result<Completed<E>, Failure> {
    let before = |error| Failure {
        error,
        prompt_committed: false,
        cache_errors: 0,
        task_id: None,
    };
    if !session.may_write() {
        return Err(before(Error::Forbidden));
    }
    if request.workspace_id != session.workspace().id() || request.session_id != session.id() {
        return Err(before(Error::WrongScope));
    }
    let ids = resume_prompt::ids(request.prompt.is_some_and(|p| !p.is_empty()))
        .map_err(|_| before(Error::EntropyUnavailable))?;
    let task_id = crate::ids::Uuid::generate()
        .map_err(|_| before(Error::EntropyUnavailable))?
        .hyphenated();
    let plan = super::prepare_resume(
        config,
        request,
        ids.as_ref()
            .map(|(message, part)| MessageIds { message, part }),
        now,
    )
    .map_err(|error| before(Error::Preparation(error)))?;
    // Validate the task before saving a prompt; no task-side preparation failure
    // should leave a newly persisted prompt behind.
    let task = resume_task::prepare(session, &plan.task, &task_id, now)
        .map_err(|error| before(Error::TaskPreparation(error)))?;
    let prompt = resume_prompt::persist(
        session,
        plan.user_message,
        now,
        services.database,
        services.memory,
        services.redis,
    )
    .map_err(|error| before(Error::Prompt(error)))?;
    let created = task
        .commit(services.database, publish)
        .map_err(|error| Failure {
            error: Error::TaskCommit(error),
            prompt_committed: prompt.committed,
            cache_errors: prompt.cache_errors,
            task_id: Some(task_id),
        })?;
    let Value::Object(mut routing) = plan.task.routing.to_value() else {
        unreachable!()
    };
    routing.remove("model_source");
    let response = Value::Object(Object::from([
        ("success".into(), Value::Bool(true)),
        (
            "message".into(),
            Value::String(format!("Task queued to resume session {}", session.id())),
        ),
        ("task_id".into(), Value::String(created.task.id().into())),
        ("session_id".into(), Value::String(session.id().into())),
        (
            "active_session_id".into(),
            Value::String(session.id().into()),
        ),
        ("routing".into(), Value::Object(routing)),
    ]));
    Ok(Completed {
        response,
        prompt_committed: prompt.committed,
        cache_errors: prompt.cache_errors,
        publication: created.publication,
    })
}

/// Publish through the authenticated registry after confirmed task creation.
/// No connected recipients is still a durable queued task, available to polling.
pub fn run_connected(
    session: &SessionBinding<'_>,
    request: Resume<'_>,
    config: &Config,
    now: &Timestamp,
    services: Services<'_, impl message_write::Database + resume_task::Database>,
    notifier: &super::resume_notify::Notifier<'_>,
) -> Result<Completed<super::resume_notify::Error>, Failure> {
    run(session, request, config, now, services, |task| {
        notifier.publish(session, task).map(|_| ())
    })
}
