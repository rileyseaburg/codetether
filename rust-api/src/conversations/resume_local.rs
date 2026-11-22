//! Local resume sequence. The caller selects the agent from the authorized
//! workspace registry. Active-session state is persisted after agent success.
use super::{
    MessageIds, Resume,
    access::SessionBinding,
    history,
    local_agent::{LocalAgent, Resumed},
    memory::MemoryHistory,
    message_write,
};
use crate::{
    json::{Object, Value},
    redis::Client,
    routing::Config,
    timestamp::Timestamp,
};
pub struct Services<'a, D> {
    pub agent: &'a LocalAgent,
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
    Message(message_write::Error),
    Persistence(message_write::CommitError),
    Agent(super::local_agent::Error),
    /// The agent completed; only the subsequent active-session commit failed.
    Activation(message_write::CommitError),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub error: Error,
    /// True only for a confirmed commit; an uncertain commit is identified in the error.
    pub prompt_committed: bool,
    pub cache_errors: usize,
}
pub struct Completed {
    pub response: Value,
    /// True only for a confirmed commit; an uncertain commit is identified in the error.
    pub prompt_committed: bool,
    pub cache_errors: usize,
}
/// Generate IDs internally after authorizing the operation.
pub fn run_with_generated_ids(
    session: &SessionBinding<'_>,
    request: Resume<'_>,
    config: &Config,
    now: &Timestamp,
    services: Services<'_, impl message_write::Database + super::active_session::Database>,
) -> Result<Completed, Failure> {
    authorize(session, &request)?;
    let ids = if request.prompt.is_some_and(|prompt| !prompt.is_empty()) {
        let generate = || {
            crate::ids::Uuid::generate()
                .map(|id| id.simple())
                .map_err(|_| before(Error::EntropyUnavailable))
        };
        Some((
            format!("msg_{}", generate()?),
            format!("prt_{}", generate()?),
        ))
    } else {
        None
    };
    let borrowed = ids
        .as_ref()
        .map(|(message, part)| MessageIds { message, part });
    run(session, request, borrowed, config, now, services)
}
fn before(error: Error) -> Failure {
    Failure {
        error,
        prompt_committed: false,
        cache_errors: 0,
    }
}
fn authorize(session: &SessionBinding<'_>, request: &Resume<'_>) -> Result<(), Failure> {
    if !session.may_write() {
        return Err(before(Error::Forbidden));
    }
    if request.workspace_id != session.workspace().id() || request.session_id != session.id() {
        return Err(before(Error::WrongScope));
    }
    Ok(())
}
pub fn run(
    session: &SessionBinding<'_>,
    request: Resume<'_>,
    ids: Option<MessageIds<'_>>,
    config: &Config,
    now: &Timestamp,
    services: Services<'_, impl message_write::Database + super::active_session::Database>,
) -> Result<Completed, Failure> {
    authorize(session, &request)?;
    let plan = super::prepare_resume(config, request, ids, now)
        .map_err(|e| before(Error::Preparation(e)))?;
    let mut prompt_committed = false;
    let mut cache_errors = 0;
    if let Some(message) = plan.user_message {
        let Value::Object(row) = message.database else {
            unreachable!("resume preparation produces a message object")
        };
        let write =
            message_write::prepare(session, &row, now).map_err(|e| before(Error::Message(e)))?;
        write
            .commit(services.database, || {
                if let Some(memory) = services.memory
                    && memory.append(session, message.cache.clone()).is_err()
                {
                    cache_errors += 1;
                }
                if let Some(redis) = services.redis
                    && history::append(redis, session, &message.cache, None, now).is_err()
                {
                    cache_errors += 1;
                }
                Ok::<(), ()>(())
            })
            .map_err(|e| before(Error::Persistence(e)))?;
        prompt_committed = true;
    }
    let payload = match &plan.local_payload {
        Some(Value::Object(payload)) => Some(payload),
        _ => None,
    };
    let resumed = services
        .agent
        .resume(session, payload)
        .map_err(|error| Failure {
            error: Error::Agent(error),
            prompt_committed,
            cache_errors,
        })?;
    super::active_session::activate(session, services.database).map_err(|error| Failure {
        error: Error::Activation(error),
        prompt_committed,
        cache_errors,
    })?;
    let mut response = Object::from([
        ("success".into(), Value::Bool(true)),
        ("session_id".into(), Value::String(session.id().into())),
        (
            "active_session_id".into(),
            Value::String(session.id().into()),
        ),
    ]);
    match resumed {
        Resumed::Initialized => {
            response.insert(
                "message".into(),
                Value::String("Session initialized".into()),
            );
        }
        Resumed::Message(result) => {
            response.insert("message".into(), Value::String("Session resumed".into()));
            response.insert("response".into(), result);
        }
    }
    Ok(Completed {
        response: Value::Object(response),
        prompt_committed,
        cache_errors,
    })
}
