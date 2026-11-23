//! A2A text messages become durable tasks through a verified workspace/context.
use super::{Content, Role, SendMessageRequest, WireModel, dispatch::Error};
use crate::{
    conversations::{access::WorkspaceBinding, message_write::CommitError, resume_task::Created},
    dispatch::Prepared,
    execution::AgentTask,
    json::{self, Object, Value},
    routing,
    timestamp::Timestamp,
};
pub const SQL: &str = include_str!("../../../sql/create_a2a_task.sql");
pub trait Database {
    fn commit_a2a_task(&mut self, parameters: &[Value]) -> Result<Vec<String>, CommitError>;
}
pub struct Write {
    task: AgentTask,
    parameters: Vec<Value>,
}
/// The workspace is a CodeTether routing extension, not an identity assertion.
pub fn workspace(request: &SendMessageRequest) -> Result<&str, Error> {
    if request.message.role != Role::User
        || request.message.message_id.is_empty()
        || request.message.message_id.len() > 1024
        || request.message.message_id.chars().any(char::is_control)
    {
        return Err(Error::InvalidParams);
    }
    if request.message.task_id.is_some()
        || !request.message.reference_task_ids.is_empty()
        || !request.message.extensions.is_empty()
    {
        return Err(Error::UnsupportedOperation);
    }
    if request
        .message
        .context_id
        .as_ref()
        .is_some_and(|id| id.is_empty() || id.len() > 1024 || id.chars().any(char::is_control))
    {
        return Err(Error::InvalidParams);
    }
    let config = request
        .configuration
        .as_ref()
        .ok_or(Error::UnsupportedOperation)?;
    if config.push_notification.is_some() {
        return Err(Error::PushUnsupported);
    }
    if !config.return_immediately
        || config
            .accepted_output_modes
            .iter()
            .any(|m| m != "text/plain")
    {
        return Err(Error::UnsupportedOperation);
    }
    if request.message.parts.is_empty()
        || request
            .message
            .parts
            .iter()
            .any(|p| !matches!(p.content, Content::Text(_)))
    {
        return Err(Error::UnsupportedOperation);
    }
    let Some(Value::String(workspace)) = request
        .metadata
        .as_ref()
        .and_then(|m| m.get("codetetherWorkspaceId"))
    else {
        return Err(Error::InvalidParams);
    };
    if workspace.is_empty() || workspace.len() > 1024 || workspace.chars().any(char::is_control) {
        return Err(Error::InvalidParams);
    }
    Ok(workspace)
}
pub fn prepare(
    request: &SendMessageRequest,
    binding: &WorkspaceBinding,
    config: &routing::Config,
    now: &Timestamp,
    history: Option<&str>,
) -> Result<Write, Error> {
    if workspace(request)? != binding.id() || !binding.may_write() {
        return Err(Error::Forbidden);
    }
    if request
        .tenant
        .as_deref()
        .is_some_and(|t| t != binding.tenant_id())
    {
        return Err(Error::Forbidden);
    }
    let text: Vec<_> = request
        .message
        .parts
        .iter()
        .map(|p| match &p.content {
            Content::Text(s) => s.as_str(),
            _ => unreachable!(),
        })
        .collect();
    let message = text.join("\n");
    if message.trim().is_empty() || request.message.context_id.is_some() != history.is_some() {
        return Err(Error::InvalidParams);
    }
    let prompt = match history {
        Some(history) => {
            format!("Previous conversation (JSON):\n{history}\n\nNew message:\n{message}")
        }
        None => message.clone(),
    };
    if prompt.trim().is_empty()
        || prompt.len() > 1024 * 1024
        || prompt.contains('\0')
        || json::encode(&request.to_value()).len() > 1024 * 1024
    {
        return Err(Error::InvalidParams);
    }
    let identity = Value::Array(vec![
        Value::String(binding.tenant_id().into()),
        Value::String(request.message.message_id.clone()),
    ]);
    let id = format!(
        "a2a-{}",
        crate::hash::sha256(json::encode(&identity).as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let metadata = Object::from([
        ("source".into(), Value::String("a2a".into())),
        (
            "tenant_id".into(),
            Value::String(binding.tenant_id().into()),
        ),
        ("a2a_request".into(), request.to_value()),
    ]);
    let (routing, metadata) = config
        .select(routing::Request {
            prompt: &prompt,
            agent_type: "build",
            file_count: 0,
            metadata: &metadata,
            model: None,
            model_ref: None,
            target_agent: None,
            personality: None,
        })
        .map_err(|_| Error::InvalidParams)?;
    let prepared = Prepared {
        arguments: Object::from([
            ("codebase_id".into(), Value::String(binding.id().into())),
            (
                "title".into(),
                Value::String(prompt.chars().take(100).collect()),
            ),
            ("prompt".into(), Value::String(prompt)),
            ("agent_type".into(), Value::String("build".into())),
            ("priority".into(), Value::from(0_i64)),
            ("metadata".into(), Value::Object(metadata)),
        ]),
        routing,
    };
    let mut task = AgentTask::from_prepared(&prepared, &id, now, |w| w == binding.id())
        .map_err(|_| Error::InvalidParams)?;
    task.set_a2a_context(
        request
            .message
            .context_id
            .clone()
            .unwrap_or_else(|| id.clone()),
    );
    let row = task.database_values(now);
    let mut parameters = vec![
        Value::String(id),
        Value::String(binding.id().into()),
        Value::String(binding.tenant_id().into()),
    ];
    for key in ["title", "prompt", "agent_type", "priority"] {
        parameters.push(row[key].clone());
    }
    parameters.push(Value::String(json::encode(&row["metadata"])));
    parameters.push(Value::String(now.isoformat()));
    parameters.push(
        request
            .message
            .context_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    parameters.push(Value::String(message));
    Ok(Write { task, parameters })
}
impl Write {
    pub fn commit<E>(
        self,
        database: &mut impl Database,
        publish: impl FnOnce(&AgentTask) -> Result<(), E>,
    ) -> Result<Created<E>, CommitError> {
        let rows = database.commit_a2a_task(&self.parameters)?;
        match rows.as_slice() {
            [id] if id == self.task.id() => {
                let publication = publish(&self.task);
                Ok(Created {
                    task: self.task,
                    publication,
                })
            }
            [] => Err(CommitError::Denied),
            _ => Err(CommitError::InvalidResult),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> SendMessageRequest {
        SendMessageRequest::from_value(&json::parse(r#"{"message":{"messageId":"one","role":"ROLE_USER","parts":[{"text":"work"}]},"configuration":{"returnImmediately":true},"metadata":{"codetetherWorkspaceId":"workspace"}}"#).unwrap()).unwrap()
    }
    #[test]
    fn unsupported_semantics_are_rejected_before_preparation() {
        assert_eq!(workspace(&request()).unwrap(), "workspace");
        let mut input = request();
        input.message.context_id = Some("context".into());
        assert_eq!(workspace(&input).unwrap(), "workspace");
        let mut input = request();
        input.message.task_id = Some("task".into());
        assert_eq!(workspace(&input).err(), Some(Error::UnsupportedOperation));
        let mut input = request();
        input.configuration.as_mut().unwrap().return_immediately = false;
        assert_eq!(workspace(&input).err(), Some(Error::UnsupportedOperation));
        let mut input = request();
        input.message.parts[0].content = Content::Url("https://example.test/file".into());
        assert_eq!(workspace(&input).err(), Some(Error::UnsupportedOperation));
        let mut input = request();
        input.message.message_id.clear();
        assert_eq!(workspace(&input).err(), Some(Error::InvalidParams));
    }
    struct Store(Result<Vec<String>, CommitError>);
    impl Database for Store {
        fn commit_a2a_task(&mut self, _: &[Value]) -> Result<Vec<String>, CommitError> {
            self.0.clone()
        }
    }
    fn write() -> Write {
        let now = Timestamp::from_value(&Value::String("2026-11-23T00:00:00Z".into())).unwrap();
        Write {
            task: AgentTask::from_row(
                &Object::from([("id".into(), Value::String("task".into()))]),
                &now,
            )
            .unwrap(),
            parameters: vec![],
        }
    }
    #[test]
    fn failed_or_ambiguous_commits_do_not_publish() {
        for result in [
            Err(CommitError::Unavailable),
            Err(CommitError::OutcomeUnknown),
            Ok(vec![]),
            Ok(vec!["wrong".into()]),
        ] {
            assert!(
                write()
                    .commit(&mut Store(result), |_| -> Result<(), ()> {
                        panic!("published uncommitted task")
                    })
                    .is_err()
            );
        }
        let created = write()
            .commit(&mut Store(Ok(vec!["task".into()])), |_| Err(()))
            .unwrap();
        assert_eq!(created.task.id(), "task");
        assert!(created.publication.is_err());
    }
}
