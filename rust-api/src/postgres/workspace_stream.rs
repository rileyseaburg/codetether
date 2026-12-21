//! Demand-driven workspace SSE over durable task discovery and output replay.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{access_failure, failure},
    task_output, task_output_stream, workspace_event_source,
};
use crate::{
    http::{
        Outgoing, Request, Response,
        events::{Event, EventStream},
    },
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    workspace_events,
};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

pub fn route(path: &str) -> Option<String> {
    let tail = path
        .strip_prefix("/v1/agent/workspaces/")
        .or_else(|| path.strip_prefix("/v1/agent/codebases/"))?;
    crate::conversations::worker_sync_http::segment(tail.strip_suffix("/events")?)
}
pub(super) fn authorize<A: Authenticate>(
    runtime: &Runtime<A>,
    user: &Object,
    resource: &Object,
) -> Result<(), Error> {
    let permission = if resource.get("type") == Some(&Value::String("task".into())) {
        "tasks:read"
    } else {
        "codebases:read"
    };
    let input =
        build_input(user, permission, resource, &runtime.roles).map_err(|_| Error::Forbidden)?;
    match runtime.opa.evaluate(Rule::Access, &input) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::Forbidden),
        Err(_) => Err(Error::Unavailable),
    }
}
pub(super) fn user<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
) -> Result<Object, Response> {
    runtime
        .authentication
        .authenticate(request)
        .map_err(access_failure)?
        .verify()
        .map_err(access_failure)
}
fn error(e: Error) -> Response {
    failure(
        if e == Error::Forbidden { 403 } else { 503 },
        "workspace_stream_unavailable",
    )
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn frame(name: &str, value: Value) -> io::Result<Event> {
    Event::json_with_limit(Some(name), None, &value, 2 * 1024 * 1024).map_err(|_| invalid())
}
fn string<'a>(row: &'a Object, key: &str) -> io::Result<&'a str> {
    match row.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(invalid()),
    }
}
fn optional<'a>(row: &'a Object, key: &str) -> Option<&'a str> {
    match row.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn number(row: &Object, key: &str) -> io::Result<i64> {
    match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| invalid()),
        _ => Err(invalid()),
    }
}

pub fn handle<A: Authenticate + Send + Sync + 'static>(
    runtime: &Arc<Runtime<A>>,
    request: Request,
) -> Outgoing {
    let Some(workspace) = route(request.path()) else {
        return failure(404, "not_found").into();
    };
    let initial_user = match user(runtime, &request) {
        Ok(v) => v,
        Err(r) => return r.into(),
    };
    let Some(binding) = task_output_stream::binding(&initial_user) else {
        return failure(403, "tenant_identity_required").into();
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r.into();
    }
    if !request.body.is_empty()
        || request.target.contains('?')
        || request.header_values("last-event-id").next().is_some()
    {
        return failure(422, "invalid_workspace_stream_query").into();
    }
    let global = workspace == "global";
    if !global {
        match super::local_workspace_stream::handle(runtime, &request, &initial_user, &workspace) {
            Ok(Some(outgoing)) => return outgoing,
            Ok(None) => (),
            Err(response) => return response.into(),
        }
    }

    let global_resource = Object::from([
        ("id".into(), Value::String("global".into())),
        ("tenant_id".into(), Value::String(binding.1.clone())),
        ("type".into(), Value::String("workspace".into())),
    ]);
    let mut state = State::default();
    let prefix = if global {
        if let Err(e) = authorize(runtime, &initial_user, &global_resource) {
            return error(e).into();
        }
        frame(
            "status",
            Value::Object(Object::from([
                ("status".into(), Value::String("idle".into())),
                ("workspace".into(), Value::String("global".into())),
            ])),
        )
    } else {
        let page = match workspace_event_source::page(
            &runtime.database,
            &binding.1,
            &workspace,
            None,
            100,
            |r| authorize(runtime, &initial_user, r),
        ) {
            Ok(Some(page)) => page,
            Ok(None) => return failure(404, "workspace_not_found").into(),
            Err(e) => return error(e).into(),
        };
        let worker = page
            .workspace
            .get("worker_id")
            .cloned()
            .unwrap_or(Value::Null);
        state.load(page);
        frame(
            "connected",
            Value::Object(Object::from([
                ("workspace_id".into(), Value::String(workspace.clone())),
                ("status".into(), Value::String("connected".into())),
                ("remote".into(), Value::Bool(true)),
                ("worker_id".into(), worker),
            ])),
        )
    };
    let prefix = match prefix {
        Ok(p) => p,
        Err(_) => return failure(503, "workspace_stream_unavailable").into(),
    };
    let state = Arc::new(Mutex::new(state));
    let source_state = state.clone();
    let check_state = state;
    let source_runtime = runtime.clone();
    let check_runtime = runtime.clone();
    let request = Arc::new(request);
    let source_request = request.clone();
    let check_request = request;
    let source_workspace = workspace.clone();
    let check_workspace = workspace;
    let source_binding = binding.clone();
    let check_binding = binding;
    let (guard, stream) = EventStream::channel(1).expect("fixed capacity");
    let stream = stream
        .with_guard(guard)
        .with_source(move || {
            if global {
                return Ok(None);
            }
            let mut state = source_state.lock().map_err(|_| invalid())?;
            if state.next_poll.is_some_and(|t| Instant::now() < t) {
                return Ok(None);
            }
            let user = user(&source_runtime, &source_request)
                .map_err(|_| io::ErrorKind::PermissionDenied)?;
            if task_output_stream::binding(&user).as_ref() != Some(&source_binding) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if state.tasks.is_empty() {
                if state.scan_done {
                    state.scan_done = false;
                    state.next_after = None;
                    state.next_poll = Some(Instant::now() + Duration::from_secs(1));
                    return Ok(None);
                }
                let page = workspace_event_source::page(
                    &source_runtime.database,
                    &source_binding.1,
                    &source_workspace,
                    state.next_after.as_deref(),
                    100,
                    |r| authorize(&source_runtime, &user, r),
                )
                .map_err(|_| io::ErrorKind::PermissionDenied)?
                .ok_or(io::ErrorKind::PermissionDenied)?;
                state.load(page);
            }
            state.next(
                |task, cursor| {
                    task_output::read_workspace_one(
                        &source_runtime.database,
                        &source_binding.1,
                        &source_workspace,
                        task,
                        cursor,
                        |r| authorize(&source_runtime, &user, r),
                    )
                    .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?
                    .ok_or_else(|| io::ErrorKind::PermissionDenied.into())
                },
                &source_workspace,
            )
        })
        .with_delivery_check(move || {
            let Ok(user) = user(&check_runtime, &check_request) else {
                return false;
            };
            if task_output_stream::binding(&user).as_ref() != Some(&check_binding) {
                return false;
            }
            if global {
                return authorize(&check_runtime, &user, &global_resource).is_ok();
            }
            let Ok(state) = check_state.lock() else {
                return false;
            };
            if let Some(task) = &state.delivery_task {
                return matches!(
                    task_output::read_workspace_one(
                        &check_runtime.database,
                        &check_binding.1,
                        &check_workspace,
                        task,
                        i64::MAX,
                        |r| authorize(&check_runtime, &user, r)
                    ),
                    Ok(Some(_))
                );
            }
            matches!(
                workspace_event_source::page(
                    &check_runtime.database,
                    &check_binding.1,
                    &check_workspace,
                    None,
                    1,
                    |r| authorize(&check_runtime, &user, r)
                ),
                Ok(Some(_))
            )
        });
    match stream
        .with_prefix(vec![prefix])
        .and_then(|s| s.with_deadline(SystemTime::now() + Duration::from_secs(900)))
    {
        Ok(s) => Outgoing::Events(s),
        Err(_) => failure(503, "workspace_stream_unavailable").into(),
    }
}

#[derive(Default)]
struct Progress {
    terminal_hash: Option<[u8; 32]>,
    cursor: i64,
    status: Option<Value>,
    result_hash: Option<[u8; 32]>,
    result_index: usize,
}
#[derive(Default)]
struct State {
    offline: bool,
    tasks: VecDeque<Object>,
    progress: BTreeMap<String, Progress>,
    next_after: Option<String>,
    scan_done: bool,
    next_poll: Option<Instant>,
    delivery_task: Option<String>,
}
impl State {
    fn load(&mut self, page: workspace_event_source::Page) {
        self.offline =
            !matches!(page.workspace.get("worker_id"),Some(Value::String(s)) if !s.is_empty());
        self.tasks = page.tasks.into();
        self.next_after = page.next_after;
        self.scan_done = self.next_after.is_none();
        self.next_poll = None;
    }
    fn next(
        &mut self,
        mut read: impl FnMut(&str, i64) -> io::Result<Object>,
        workspace: &str,
    ) -> io::Result<Option<Event>> {
        // Each pull does bounded work even when output lines produce no frame.
        let Some(row) = self.tasks.front() else {
            return Ok(None);
        };
        let id = string(row, "id")?.to_owned();
        if !self.progress.contains_key(&id) && self.progress.len() >= 4096 {
            return Err(invalid());
        }
        let progress = self.progress.entry(id.clone()).or_default();
        self.delivery_task = Some(id.clone());
        let status = row.get("status").ok_or_else(invalid)?;
        let previous = progress.status.replace(status.clone());
        if previous.as_ref().is_some_and(|s| s != status) {
            return frame(
                "status",
                Value::Object(Object::from([
                    ("status".into(), status.clone()),
                    ("task_id".into(), Value::String(id)),
                    ("workspace_id".into(), Value::String(workspace.into())),
                    (
                        "session_id".into(),
                        row.get("session_id").cloned().unwrap_or(Value::Null),
                    ),
                    (
                        "resume_session_id".into(),
                        row.get("session_id").cloned().unwrap_or(Value::Null),
                    ),
                ])),
            )
            .map(Some);
        }
        if progress.cursor < number(row, "output_cursor")? {
            let page = read(&id, progress.cursor)?;
            let Some(Value::Array(chunks)) = page.get("outputs") else {
                return Err(invalid());
            };
            if let Some(Value::Object(chunk)) = chunks.first() {
                let next = number(chunk, "cursor")?;
                if next <= progress.cursor {
                    return Err(invalid());
                }
                progress.cursor = next;
                if let Some(Value::Object(event)) = chunk.get("event")
                    && event.contains_key("properties")
                {
                    return workspace_events::agent_frame(event, workspace, Some((&id, chunk)))
                        .map(Some)
                        .map_err(|_| invalid());
                }
                if matches!(chunk.get("event"), Some(Value::Object(_)))
                    && let [summary] = workspace_events::actions::project(chunk).as_slice()
                {
                    let mut fields = summary.clone();
                    fields.insert("task_id".into(), Value::String(id));
                    fields.insert("workspace_id".into(), Value::String(workspace.into()));
                    let name = if optional(&fields, "type") == Some("tool") { "part.tool" } else { "status" };
                    return frame(name, Value::Object(fields)).map(Some);
                }
                return workspace_events::output_frame(
                    string(chunk, "output")?,
                    &id,
                    optional(chunk, "worker_id"),
                    optional(row, "session_id"),
                    Some((workspace, chunk)),
                )
                .map_err(|_| invalid());
            }
            return Err(invalid());
        }
        let failed = status == &Value::String("failed".into());
        let completed = status == &Value::String("completed".into());
        if failed || (self.offline && completed) {
            let result = row.get("result").cloned().unwrap_or(Value::Null);
            let error = optional(row, "error").filter(|s| !s.is_empty());
            if error.is_some() || (result != Value::Null && result != Value::String(String::new()))
            {
                let payload = Value::Object(Object::from([
                    (
                        "type".into(),
                        Value::String(if failed { "error" } else { "status" }.into()),
                    ),
                    (
                        "message".into(),
                        Value::String(
                            if failed {
                                error.unwrap_or("Task failed")
                            } else {
                                "Task completed"
                            }
                            .into(),
                        ),
                    ),
                    ("task_id".into(), Value::String(id.clone())),
                    ("workspace_id".into(), Value::String(workspace.into())),
                    (
                        "title".into(),
                        row.get("title").cloned().unwrap_or(Value::Null),
                    ),
                    (
                        "session_id".into(),
                        row.get("session_id").cloned().unwrap_or(Value::Null),
                    ),
                    (
                        "resume_session_id".into(),
                        row.get("session_id").cloned().unwrap_or(Value::Null),
                    ),
                    ("result".into(), result),
                ]));
                let hash = crate::hash::sha256(json::encode(&payload).as_bytes());
                if progress.terminal_hash != Some(hash) {
                    progress.terminal_hash = Some(hash);
                    return frame("message", payload).map(Some);
                }
            }
            self.tasks.pop_front();
            return Ok(None);
        }
        progress.terminal_hash = None;
        if status == &Value::String("completed".into()) {
            if let Some(result) = row
                .get("result")
                .filter(|v| **v != Value::Null && **v != Value::String(String::new()))
            {
                let hash = crate::hash::sha256(json::encode(result).as_bytes());
                if progress.result_hash != Some(hash) {
                    progress.result_hash = Some(hash);
                    progress.result_index = 0;
                }
                let result = match result {
                    Value::String(s) => json::parse(s).unwrap_or_else(|_| {
                        Value::Object(Object::from([
                            ("type".into(), Value::String("text".into())),
                            ("content".into(), Value::String(s.clone())),
                        ]))
                    }),
                    v => v.clone(),
                };
                let is_list = matches!(result, Value::Array(_));
                let values = match result {
                    Value::Array(v) => v,
                    v => vec![v],
                };
                if let Some(value) = values.get(progress.result_index) {
                    progress.result_index += 1;
                    let mut value = value.clone();
                    let name = if let Value::Object(ref mut fields) = value {
                        if !fields.contains_key("session_id") {
                            fields.insert(
                                "session_id".into(),
                                row.get("session_id").cloned().unwrap_or(Value::Null),
                            );
                        }
                        if is_list {
                            optional(fields, "type").unwrap_or("message").to_owned()
                        } else {
                            "message".into()
                        }
                    } else if is_list {
                        value = Value::Object(Object::from([
                            ("type".into(), Value::String("text".into())),
                            (
                                "content".into(),
                                Value::String(match value {
                                    Value::String(s) => s,
                                    v => json::encode(&v),
                                }),
                            ),
                        ]));
                        "message".into()
                    } else {
                        "message".into()
                    };
                    // The result may contain worker-provided routing fields.
                    // Bind both object results and normalized list entries here.
                    if let Value::Object(fields) = &mut value {
                        fields.insert("task_id".into(), Value::String(id));
                        fields.insert("workspace_id".into(), Value::String(workspace.into()));
                    }
                    return frame(&name, value).map(Some);
                }
            }
        } else {
            progress.result_hash = None;
            progress.result_index = 0;
        }
        self.tasks.pop_front();
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod activity;
    fn row(error: &str) -> Object {
        Object::from([
            ("id".into(), Value::String("task".into())),
            ("status".into(), Value::String("failed".into())),
            ("output_cursor".into(), Value::from(0_i64)),
            ("title".into(), Value::String("Failed task".into())),
            ("error".into(), Value::String(error.into())),
            ("session_id".into(), Value::String("session".into())),
        ])
    }
    #[test]
    fn failed_payload_is_emitted_once_and_changes_are_not_lost() {
        let mut state = State::default();
        state.tasks.push_back(row("first error"));
        let first = state
            .next(|_, _| panic!("no output to fetch"), "workspace")
            .unwrap()
            .unwrap();
        let text = std::str::from_utf8(first.as_bytes()).unwrap();
        assert!(text.contains("first error"));
        assert!(text.contains("session"));
        assert!(text.starts_with("event: message\n"));
        assert!(state.next(|_, _| panic!(), "workspace").unwrap().is_none());
        state.tasks.push_back(row("first error"));
        assert!(state.next(|_, _| panic!(), "workspace").unwrap().is_none());
        state.tasks.push_back(row("updated error"));
        let changed = state.next(|_, _| panic!(), "workspace").unwrap().unwrap();
        assert!(
            std::str::from_utf8(changed.as_bytes())
                .unwrap()
                .contains("updated error")
        );
    }
}
