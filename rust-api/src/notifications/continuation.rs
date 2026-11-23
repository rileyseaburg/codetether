//! Convert an email reply into a durable task for an already authorized session.
//! The caller authenticates ingress, authorizes the sender and resolves the session.
use super::{email, reply::Reply};
use crate::{
    conversations::{self, MessageIds, Resume, access::SessionBinding, resume_task},
    json::{self, Object, Value},
    routing::Config,
    timestamp::Timestamp,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Forbidden,
    WrongScope,
    InvalidInput,
    Preparation,
}

pub struct Delivery<'a> {
    /// Stable provider delivery identity, verified by the ingress adapter.
    pub id: &'a str,
    /// Metadata only; this address does not establish an authenticated identity.
    pub from: &'a str,
    pub to: &'a str,
    pub reply: &'a Reply,
}

/// A duplicate delivery gets the same task ID within a tenant. The creation-only
/// writer rejects duplicate IDs without publishing again. A duplicate rejection
/// is not proof that an earlier task had identical content or was executed.
pub fn prepare(
    session: &SessionBinding<'_>,
    delivery: Delivery<'_>,
    config: &Config,
    now: &Timestamp,
) -> Result<Write, Error> {
    if !session.may_write() {
        return Err(Error::Forbidden);
    }
    let reply = delivery.reply;
    if reply.target.session != session.id()
        || reply
            .target
            .workspace
            .as_deref()
            .is_some_and(|w| w != session.workspace().id())
    {
        return Err(Error::WrongScope);
    }
    if delivery.id.is_empty()
        || delivery.id.len() > 1024
        || delivery.id.chars().any(char::is_control)
        || email::address(delivery.from).is_err()
        || email::address(delivery.to).is_err()
        || reply.subject.len() > 4096
        || reply.subject.chars().any(char::is_control)
        || reply.text.len() > 1_048_576
        || reply.text.trim().chars().count() < 3
        || reply
            .text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(Error::InvalidInput);
    }
    let identity = Value::Array(vec![
        Value::String("email-continuation-v1".into()),
        Value::String(session.workspace().tenant_id().into()),
        Value::String(delivery.id.into()),
    ]);
    let digest = crate::hash::sha256(json::encode(&identity).as_bytes());
    let id = format!(
        "email-{}",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let prompt = format!(
        "[Email Reply from {}]\n\nSubject: {}\n\n{}",
        delivery.from, reply.subject, reply.text
    );
    let mut plan = conversations::prepare_resume(
        config,
        Resume {
            workspace_id: session.workspace().id(),
            session_id: session.id(),
            prompt: Some(&prompt),
            agent: "build",
            model: reply.model.as_deref(),
            model_ref: None,
            worker_personality: None,
        },
        Some(MessageIds {
            message: &id,
            part: &id,
        }),
        now,
    )
    .map_err(|_| Error::Preparation)?;
    plan.task.arguments.insert(
        "title".into(),
        Value::String(format!(
            "Email reply: {}",
            reply.subject.chars().take(50).collect::<String>()
        )),
    );
    let Some(Value::Object(mut metadata)) = plan.task.arguments.remove("metadata") else {
        return Err(Error::Preparation);
    };
    for (key, value) in [
        ("source", "email_reply"),
        ("from_email", delivery.from),
        ("original_subject", reply.subject.as_str()),
        ("tenant_id", session.workspace().tenant_id()),
        ("delivery_id", delivery.id),
    ] {
        metadata.insert(key.into(), Value::String(value.into()));
    }
    metadata.insert("received_at".into(), Value::String(now.isoformat()));
    if reply.model.is_some() {
        metadata.insert("model_source".into(), Value::String("email_subject".into()));
    }
    plan.task
        .arguments
        .insert("metadata".into(), Value::Object(metadata));
    // As in the legacy email path, queue the prompt in the task. Do not write a
    // separate conversation message before the task commit can be confirmed.
    let task =
        resume_task::prepare(session, &plan.task, &id, now).map_err(|_| Error::Preparation)?;
    let audit = Value::String(json::encode(&Value::Object(Object::from([
        ("from".into(), Value::String(delivery.from.into())),
        ("to".into(), Value::String(delivery.to.into())),
        ("subject".into(), Value::String(reply.subject.clone())),
        ("text".into(), Value::String(reply.text.clone())),
    ]))));
    Ok(Write { task, audit })
}

pub const SQL: &str = include_str!("../../sql/create_email_continuation.sql");
/// Return task IDs only after the receipt, task and audit record commit.
pub trait Database {
    fn commit_email_task(
        &mut self,
        parameters: &[Value],
    ) -> Result<Vec<String>, conversations::message_write::CommitError>;
}
pub struct Write {
    task: resume_task::Write,
    audit: Value,
}
impl Write {
    pub fn commit<E>(
        self,
        database: &mut impl Database,
        publish: impl FnOnce(&crate::execution::AgentTask) -> Result<(), E>,
    ) -> Result<resume_task::Created<E>, conversations::message_write::CommitError> {
        struct Adapter<'a, D>(&'a mut D, Value);
        impl<D: Database> resume_task::Database for Adapter<'_, D> {
            fn commit_resume_task(
                &mut self,
                sql: &str,
                parameters: &[Value],
            ) -> Result<Vec<String>, conversations::message_write::CommitError> {
                if sql != resume_task::SQL {
                    return Err(conversations::message_write::CommitError::InvalidResult);
                }
                let mut parameters = parameters.to_vec();
                parameters.push(self.1.clone());
                self.0.commit_email_task(&parameters)
            }
        }
        self.task
            .commit(&mut Adapter(database, self.audit), publish)
    }
}
