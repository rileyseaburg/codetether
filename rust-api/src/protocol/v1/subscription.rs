//! Current A2A subscription over committed task snapshots and bounded SSE.
use super::{Task, WireModel, dispatch::Error};
use crate::{
    http::events::{Event, EventStream},
    json::{Object, Value},
    protocol::rpc::tasks::{AccessError, TaskAccess},
    tasks::{Repository, TaskService},
};
use std::sync::{Arc, Mutex};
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
    if id.is_empty() || !matches!(rpc_id, Value::Null | Value::String(_) | Value::Number(_)) {
        return Err(Error::InvalidParams);
    }
    check(access.as_ref(), id)?;
    let first = load(&tasks, id)?;
    if first.status.state.is_terminal() {
        return Err(Error::UnsupportedOperation);
    }
    let context = first
        .context_id
        .filter(|c| !c.is_empty())
        .ok_or(Error::InvalidResponse)?;
    let (sender, stream) = EventStream::channel(64).map_err(|_| Error::Unavailable)?;
    // Callbacks acquire this gate before reading storage. Holding it during
    // subscription/snapshot setup prevents a queued older snapshot following
    // the initial prefix. TaskService invokes handlers outside its registry lock.
    let gate = Arc::new(Mutex::new(()));
    let setup = gate.lock().map_err(|_| Error::Unavailable)?;
    let callback_gate = gate.clone();
    let weak_tasks = Arc::downgrade(&tasks);
    let task_id = id.to_owned();
    let expected_context = context.clone();
    let callback_rpc = rpc_id.clone();
    let subscription = tasks
        .subscribe(id.into(), move |_| {
            let Ok(_guard) = callback_gate.lock() else {
                return;
            };
            let result = check(access.as_ref(), &task_id).and_then(|()| {
                let tasks = weak_tasks.upgrade().ok_or(Error::Unavailable)?;
                let task = load(&tasks, &task_id)?;
                if task.context_id.as_deref() != Some(&expected_context) {
                    return Err(Error::InvalidResponse);
                }
                Ok(task)
            });
            let event = match result {
                Ok(task) => snapshot(&callback_rpc, &task).or_else(|_| failure(&callback_rpc)),
                Err(_) => failure(&callback_rpc),
            };
            if let Ok(event) = event {
                let _ = sender.send(event);
            }
        })
        .map_err(|_| Error::Unavailable)?;
    let initial = load(&tasks, id)?;
    if initial.context_id.as_deref() != Some(&context) {
        return Err(Error::InvalidResponse);
    }
    let initial_event = snapshot(&rpc_id, &initial).map_err(|_| Error::InvalidResponse)?;
    let stream = stream
        .with_guard(subscription)
        .with_prefix(vec![initial_event])
        .map_err(|_| Error::Unavailable)?;
    drop(setup);
    Ok(stream)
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
fn snapshot(id: &Value, task: &Task) -> Result<Event, crate::http::events::EventError> {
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
