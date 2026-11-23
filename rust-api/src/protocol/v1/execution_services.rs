//! A2A views of the shared worker execution store. No second task database.
use super::{
    Artifact, Content, Part, Task, TaskState, TaskStatus,
    dispatch::{Error, Sent, Services},
    stored_services::RequestAuthorization,
};
use crate::{
    execution::{
        AgentTask, Status,
        repository::{self, Repository},
    },
    http::Request,
    json::Value,
    protocol::rpc::tasks::{AccessError, TaskAccess},
    timestamp::{ProtoTimestamp, Timestamp},
};

pub struct ExecutionServices<'a, R, A> {
    pub repository: &'a R,
    pub submit: &'a mut super::stored_services::Submission<'a>,
    pub access: &'a A,
    pub now: &'a Timestamp,
    pub authorize_request: &'a mut RequestAuthorization<'a>,
}
impl<R: Repository, A: TaskAccess> Services for ExecutionServices<'_, R, A> {
    fn authorize(
        &mut self,
        request: &Request,
        method: &str,
        tenant: Option<&str>,
    ) -> Result<(), Error> {
        (self.authorize_request)(request, method, tenant)
    }
    fn send(&mut self, request: &super::SendMessageRequest) -> Result<Sent, Error> {
        (self.submit)(request)
    }
    fn get(&mut self, request: &super::GetTaskRequest) -> Result<Task, Error> {
        self.access
            .check("tasks:read", &request.id)
            .map_err(access_error)?;
        project(
            &self
                .repository
                .get(&request.id)
                .map_err(storage_error)?
                .ok_or(Error::NotFound)?,
        )
    }
    fn cancel(&mut self, request: &super::CancelTaskRequest) -> Result<Task, Error> {
        self.access
            .check("tasks:write", &request.id)
            .map_err(access_error)?;
        project(
            &self
                .repository
                .cancel_pending(&request.id, self.now)
                .map_err(storage_error)?
                .ok_or(Error::NotFound)?,
        )
    }
    fn list(
        &mut self,
        request: &super::ListTasksRequest,
    ) -> Result<super::ListTasksResponse, Error> {
        let mut visible = Vec::new();
        for task in self.repository.list().map_err(storage_error)? {
            match self.access.check("tasks:read", task.id()) {
                Ok(()) => visible.push(project(&task)?),
                Err(AccessError::Forbidden) => (),
                Err(error) => return Err(access_error(error)),
            }
        }
        super::list_page::page(visible, request)
    }
}
fn storage_error(error: repository::Error) -> Error {
    match error {
        repository::Error::NotCancelable => Error::NotCancelable,
        _ => Error::Unavailable,
    }
}
pub(crate) fn access_error(error: AccessError) -> Error {
    match error {
        AccessError::Unauthenticated => Error::Unauthorized,
        AccessError::Forbidden => Error::Forbidden,
        AccessError::Unavailable => Error::Unavailable,
    }
}
/// Expose result content, never internal routing, worker credentials or metadata.
pub(crate) fn project(record: &AgentTask) -> Result<Task, Error> {
    let Value::Object(row) = record.to_value() else {
        return Err(Error::InvalidResponse);
    };
    let state = match record.status() {
        Status::Pending | Status::Queued => TaskState::Submitted,
        Status::Assigned | Status::Running => TaskState::Working,
        Status::Completed => TaskState::Completed,
        Status::Failed => TaskState::Failed,
        Status::Cancelled => TaskState::Canceled,
    };
    let timestamp =
        ProtoTimestamp::from_stored(record.updated_at()).map_err(|_| Error::InvalidResponse)?;
    // A worker may attach/change its session after creation. That must not
    // change an A2A context already returned to a caller.
    let context_id = record.a2a_context_id().to_owned();
    let artifacts = match row.get("result") {
        None | Some(Value::Null) => vec![],
        Some(value) => vec![Artifact {
            artifact_id: format!("{}-result", record.id()),
            name: Some("result".into()),
            description: None,
            parts: vec![Part {
                content: match value {
                    Value::String(text) => Content::Text(text.clone()),
                    other => Content::Data(other.clone()),
                },
                metadata: None,
                filename: None,
                media_type: None,
            }],
            metadata: None,
            extensions: vec![],
        }],
    };
    let mut history = Vec::new();
    if let Some(Value::Object(metadata)) = row.get("metadata")
        && metadata.get("source") == Some(&Value::String("a2a".into()))
        && let Some(request) = metadata.get("a2a_request")
    {
        use super::WireModel;
        let input =
            super::SendMessageRequest::from_value(request).map_err(|_| Error::InvalidResponse)?;
        let mut message = input.message;
        message.context_id = Some(context_id.clone());
        message.task_id = Some(record.id().into());
        history.push(message);
    }
    Ok(Task {
        id: record.id().into(),
        context_id: Some(context_id),
        status: TaskStatus {
            state,
            message: None,
            timestamp: Some(timestamp),
        },
        artifacts,
        history,
        metadata: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{self, Object};
    #[test]
    fn projects_states_results_and_stable_context_without_internal_metadata() {
        let now = Timestamp::from_value(&Value::String("2026-11-23T00:00:00Z".into())).unwrap();
        for (stored, wire) in [
            ("pending", TaskState::Submitted),
            ("queued", TaskState::Submitted),
            ("assigned", TaskState::Working),
            ("running", TaskState::Working),
            ("completed", TaskState::Completed),
            ("failed", TaskState::Failed),
            ("cancelled", TaskState::Canceled),
        ] {
            let row = Object::from([
                ("id".into(), Value::String("task-1".into())),
                ("status".into(), Value::String(stored.into())),
                (
                    "session_id".into(),
                    Value::String("mutable-worker-session".into()),
                ),
                (
                    "metadata".into(),
                    Value::Object(Object::from([(
                        "token".into(),
                        Value::String("internal-secret".into()),
                    )])),
                ),
                ("result".into(), Value::String("answer".into())),
            ]);
            let task = project(&AgentTask::from_row(&row, &now).unwrap()).unwrap();
            assert_eq!(task.status.state, wire);
            assert_eq!(task.context_id.as_deref(), Some("task-1"));
            assert_eq!(
                task.artifacts[0].parts[0].content,
                Content::Text("answer".into())
            );
            assert!(task.metadata.is_none());
            use super::super::WireModel;
            let encoded = json::encode(&task.to_value());
            assert!(!encoded.contains("internal-secret"));
            assert!(!encoded.contains("mutable-worker-session"));
            assert_eq!(Task::from_value(&task.to_value()).unwrap(), task);
        }
    }
}

#[cfg(test)]
mod update_time_tests {
    use super::*;
    use crate::{
        json::Object,
        protocol::v1::{ListTasksRequest, WireModel},
    };

    #[test]
    fn listing_uses_committed_update_time_for_order_and_timestamp_filter() {
        let now = Timestamp::from_value(&Value::String("2026-11-23T00:00:00Z".into())).unwrap();
        let make = |id: &str, updated: &str| {
            project(
                &AgentTask::from_row(
                    &Object::from([
                        ("id".into(), Value::String(id.into())),
                        ("status".into(), Value::String("completed".into())),
                        (
                            "created_at".into(),
                            Value::String("2026-11-20T00:00:00Z".into()),
                        ),
                        (
                            "completed_at".into(),
                            Value::String("2026-11-21T00:00:00Z".into()),
                        ),
                        ("updated_at".into(), Value::String(updated.into())),
                    ]),
                    &now,
                )
                .unwrap(),
            )
            .unwrap()
        };
        let rows = vec![
            make("older", "2026-11-21T01:00:00Z"),
            make("newer", "2026-11-22T02:00:00Z"),
        ];
        let request = ListTasksRequest::from_value(&Value::Object(Object::new())).unwrap();
        let page = super::super::list_page::page(rows.clone(), &request).unwrap();
        assert_eq!(page.tasks[0].id, "newer");
        let request = ListTasksRequest::from_value(&Value::Object(Object::from([(
            "statusTimestampAfter".into(),
            Value::String("2026-11-22T00:00:00Z".into()),
        )])))
        .unwrap();
        let page = super::super::list_page::page(rows, &request).unwrap();
        assert_eq!(page.tasks.len(), 1);
        assert_eq!(page.tasks[0].id, "newer");
    }
}
