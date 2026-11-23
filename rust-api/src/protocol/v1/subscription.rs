//! Current A2A subscription over committed task snapshots and bounded SSE.
use super::{
    Artifact, ArtifactUpdate, StatusUpdate, StreamResponse, Task, WireModel, dispatch::Error,
};
use crate::{
    http::events::{Event, EventStream},
    json::{Object, Value},
    protocol::rpc::tasks::{AccessError, TaskAccess},
    tasks::{Repository, TaskService},
};
use std::sync::{Arc, Mutex};
/// Submitted tasks may already have finished before stream setup. Ordinary
/// subscriptions must still reject tasks that are terminal when opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    Subscribe,
    Submitted {
        context_id: String,
        history_length: Option<i32>,
    },
}
pub fn subscribe<R, A>(
    tasks: Arc<TaskService<R>>,
    access: Arc<A>,
    id: &str,
    rpc_id: Value,
) -> Result<EventStream, Error>
where
    R: Repository + 'static,
    A: TaskAccess + Send + Sync + 'static,
{
    open(tasks, access, id, rpc_id, Start::Subscribe)
}
pub fn open<R, A>(
    tasks: Arc<TaskService<R>>,
    access: Arc<A>,
    id: &str,
    rpc_id: Value,
    start: Start,
) -> Result<EventStream, Error>
where
    R: Repository + 'static,
    A: TaskAccess + Send + Sync + 'static,
{
    if id.is_empty() || !matches!(rpc_id, Value::Null | Value::String(_) | Value::Number(_)) {
        return Err(Error::InvalidParams);
    }
    let (submitted_context, history_length) = match &start {
        Start::Subscribe => (None, None),
        Start::Submitted {
            context_id,
            history_length,
        } => {
            if context_id.is_empty() || history_length.is_some_and(|n| n < 0) {
                return Err(Error::InvalidParams);
            }
            (Some(context_id.as_str()), *history_length)
        }
    };
    check(access.as_ref(), id)?;
    let first = load(&tasks, id)?;
    if first.status.state.is_terminal() && start == Start::Subscribe {
        return Err(Error::UnsupportedOperation);
    }
    let context = first
        .context_id
        .filter(|c| !c.is_empty())
        .ok_or(Error::InvalidResponse)?;
    if submitted_context.is_some_and(|expected| expected != context) {
        return Err(Error::InvalidResponse);
    }
    let (sender, stream) = EventStream::channel(64).map_err(|_| Error::Unavailable)?;
    // Callbacks acquire this gate before reading storage. Holding it during
    // subscription/snapshot setup prevents a queued older snapshot following
    // the initial prefix. TaskService invokes handlers outside its registry lock.
    let gate = Arc::new(Mutex::new(Vec::<Artifact>::new()));
    let mut setup = gate.lock().map_err(|_| Error::Unavailable)?;
    let callback_gate = gate.clone();
    let weak_tasks = Arc::downgrade(&tasks);
    let task_id = id.to_owned();
    let expected_context = context.clone();
    let callback_rpc = rpc_id.clone();
    let callback_access = access.clone();
    let subscription = tasks
        .subscribe_changes(id.into(), move |_| {
            let Ok(mut previous_artifacts) = callback_gate.lock() else {
                return;
            };
            let result = check(callback_access.as_ref(), &task_id).and_then(|()| {
                let tasks = weak_tasks.upgrade().ok_or(Error::Unavailable)?;
                let task = load(&tasks, &task_id)?;
                if task.context_id.as_deref() != Some(&expected_context) {
                    return Err(Error::InvalidResponse);
                }
                Ok(task)
            });
            let events = match result {
                Ok(task) => updates(&callback_rpc, &task, &previous_artifacts).inspect(|_| {
                    *previous_artifacts = task.artifacts;
                }),
                Err(error) => Err(error),
            };
            let events = events.or_else(|_| failure(&callback_rpc).map(|event| vec![event]));
            if let Ok(events) = events {
                for event in events {
                    if sender.send(event).is_err() {
                        break;
                    }
                }
            }
        })
        .map_err(|_| Error::Unavailable)?;
    let mut initial = load(&tasks, id)?;
    check(access.as_ref(), id)?;
    if initial.context_id.as_deref() != Some(&context) {
        return Err(Error::InvalidResponse);
    }
    super::dispatch::limit_history(&mut initial, history_length);
    let initial_event = snapshot(&rpc_id, &initial).map_err(|_| Error::InvalidResponse)?;
    *setup = initial.artifacts;
    let delivery_id = id.to_owned();
    let stream = stream
        .with_guard(subscription)
        .with_delivery_check(move || check(access.as_ref(), &delivery_id).is_ok())
        .with_prefix(vec![initial_event])
        .map_err(|_| Error::Unavailable)?;
    drop(setup);
    Ok(stream)
}
/// Emit complete replacements for changed artifacts, then status. The terminal
/// status closes the stream only after its artifacts have been delivered.
pub(super) fn updates(id: &Value, task: &Task, previous: &[Artifact]) -> Result<Vec<Event>, Error> {
    let context_id = task.context_id.as_ref().ok_or(Error::InvalidResponse)?;
    let mut ids = std::collections::BTreeSet::new();
    if task
        .artifacts
        .iter()
        .any(|artifact| !ids.insert(&artifact.artifact_id))
        || previous
            .iter()
            .any(|artifact| !ids.contains(&artifact.artifact_id))
    {
        // A2A has no artifact-removal event. Do not silently retain stale output
        // on the client when storage violates the append/replace contract.
        return Err(Error::InvalidResponse);
    }
    let mut events = Vec::new();
    for artifact in &task.artifacts {
        if previous.iter().any(|old| old == artifact) {
            continue;
        }
        events.push(
            event(
                id,
                StreamResponse::ArtifactUpdate(ArtifactUpdate {
                    task_id: task.id.clone(),
                    context_id: context_id.clone(),
                    artifact: artifact.clone(),
                    append: false,
                    last_chunk: true,
                    metadata: None,
                }),
            )
            .map_err(|_| Error::InvalidResponse)?,
        );
    }
    let status = event(
        id,
        StreamResponse::StatusUpdate(StatusUpdate {
            task_id: task.id.clone(),
            context_id: context_id.clone(),
            status: task.status.clone(),
            metadata: None,
        }),
    )
    .map_err(|_| Error::InvalidResponse)?;
    events.push(if task.status.state.is_terminal() {
        status.close_stream()
    } else {
        status
    });
    Ok(events)
}
pub(super) fn event(
    id: &Value,
    result: StreamResponse,
) -> Result<Event, crate::http::events::EventError> {
    Event::json(
        None,
        None,
        &Value::Object(Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), id.clone()),
            ("result".into(), result.to_value()),
        ])),
    )
}
fn check(access: &impl TaskAccess, id: &str) -> Result<(), Error> {
    access.check("tasks:read", id).map_err(|error| match error {
        AccessError::Unauthenticated => Error::Unauthorized,
        AccessError::Forbidden => Error::Forbidden,
        AccessError::Unavailable => Error::Unavailable,
    })
}
fn load<R: Repository>(tasks: &TaskService<R>, id: &str) -> Result<Task, Error> {
    let task = tasks
        .get(id)
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::NotFound)?;
    if task.id != id {
        return Err(Error::InvalidResponse);
    }
    Task::try_from(&task).map_err(|_| Error::InvalidResponse)
}
pub(super) fn snapshot(id: &Value, task: &Task) -> Result<Event, crate::http::events::EventError> {
    let event = Event::json(
        None,
        None,
        &Value::Object(Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), id.clone()),
            (
                "result".into(),
                Value::Object(Object::from([("task".into(), task.to_value())])),
            ),
        ])),
    )?;
    Ok(if task.status.state.is_terminal() {
        event.close_stream()
    } else {
        event
    })
}
fn failure(id: &Value) -> Result<Event, crate::http::events::EventError> {
    Event::json(
        None,
        None,
        &Value::Object(Object::from([
            ("jsonrpc".into(), Value::String("2.0".into())),
            ("id".into(), id.clone()),
            (
                "error".into(),
                Value::Object(Object::from([
                    ("code".into(), Value::from(-32603_i64)),
                    (
                        "message".into(),
                        Value::String("Task stream unavailable".into()),
                    ),
                ])),
            ),
        ])),
    )
    .map(Event::close_stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    fn task() -> Task {
        Task::from_value(&json::parse(r#"{"id":"task","contextId":"context","status":{"state":"TASK_STATE_COMPLETED"},"artifacts":[{"artifactId":"output","parts":[{"text":"result"}]}]}"#).unwrap()).unwrap()
    }
    fn result(event: &Event) -> StreamResponse {
        let text = std::str::from_utf8(event.as_bytes()).unwrap();
        let Value::Object(row) = json::parse(text.strip_prefix("data: ").unwrap().trim()).unwrap()
        else {
            panic!()
        };
        assert_eq!(row["id"], Value::from(7_i64));
        StreamResponse::from_value(&row["result"]).unwrap()
    }
    #[test]
    fn artifact_replacements_precede_terminal_status_and_unchanged_artifacts_are_not_repeated() {
        let task = task();
        let events = updates(&Value::from(7_i64), &task, &[]).unwrap();
        assert_eq!(events.len(), 2);
        let StreamResponse::ArtifactUpdate(artifact) = result(&events[0]) else {
            panic!()
        };
        assert_eq!(artifact.task_id, "task");
        assert_eq!(artifact.context_id, "context");
        assert!(!artifact.append);
        assert!(artifact.last_chunk);
        assert_eq!(artifact.artifact, task.artifacts[0]);
        let StreamResponse::StatusUpdate(status) = result(&events[1]) else {
            panic!()
        };
        assert_eq!(status.status, task.status);
        let unchanged = updates(&Value::from(7_i64), &task, &task.artifacts).unwrap();
        assert_eq!(unchanged.len(), 1);
        assert!(matches!(
            result(&unchanged[0]),
            StreamResponse::StatusUpdate(_)
        ));
        let mut old = task.artifacts.clone();
        old[0].name = Some("previous revision".into());
        assert_eq!(updates(&Value::from(7_i64), &task, &old).unwrap().len(), 2);
    }
    #[test]
    fn ambiguous_or_removed_artifacts_fail_instead_of_leaving_stale_client_output() {
        let mut task = task();
        let previous = task.artifacts.clone();
        task.artifacts.clear();
        assert!(matches!(
            updates(&Value::Null, &task, &previous),
            Err(Error::InvalidResponse)
        ));
        task.artifacts = vec![previous[0].clone(), previous[0].clone()];
        assert!(matches!(
            updates(&Value::Null, &task, &[]),
            Err(Error::InvalidResponse)
        ));
    }
}
