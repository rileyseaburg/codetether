//! Durable Ralph SSE. Reconnect replays history; no replica-local output cache.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_rest::{access_failure, failure},
    loop_http::Services,
    ralph_runs, task_output_stream,
};
use crate::{
    http::{
        Outgoing, Request, Response,
        events::{Event, EventStream},
    },
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/ralph/runs/")?
            .strip_suffix("/stream")?,
    )
}
fn snapshot<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    _run: &str,
) -> Result<(Object, Object), Response> {
    let identity = runtime
        .authentication
        .authenticate(request)
        .map_err(access_failure)?;
    let user = identity.verify().map_err(access_failure)?;
    let query = Request {
        method: "GET".into(),
        target: request
            .path()
            .strip_suffix("/stream")
            .ok_or_else(|| failure(422, "invalid_ralph_stream_path"))?
            .into(),
        headers: vec![],
        body: vec![],
        trailers: vec![],
    };
    let now = Timestamp::now_naive_utc().map_err(|_| failure(503, "clock_unavailable"))?;
    let response = ralph_runs::handle(
        &query,
        &identity,
        Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        },
        &now,
    );
    if response.status != 200 {
        return Err(response);
    }
    let Value::Object(record) = json::parse(
        std::str::from_utf8(&response.body).map_err(|_| failure(503, "invalid_ralph_run"))?,
    )
    .map_err(|_| failure(503, "invalid_ralph_run"))?
    else {
        return Err(failure(503, "invalid_ralph_run"));
    };
    Ok((user, record))
}
pub fn handle<A: Authenticate + Send + Sync + 'static>(
    runtime: &Arc<Runtime<A>>,
    request: Request,
) -> Outgoing {
    let Some(run) = route(request.path()) else {
        return failure(404, "not_found").into();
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
        return failure(422, "invalid_ralph_stream_query").into();
    }
    let (user, _) = match snapshot(runtime, &request, &run) {
        Ok(v) => v,
        Err(r) => return r.into(),
    };
    let Some(binding) = task_output_stream::binding(&user) else {
        return failure(403, "tenant_identity_required").into();
    };
    let state = Arc::new(Mutex::new(State::default()));
    let source_state = Arc::clone(&state);
    let check_state = state;
    let source_runtime = Arc::clone(runtime);
    let check_runtime = Arc::clone(runtime);
    let request = Arc::new(request);
    let source_request = Arc::clone(&request);
    let check_request = request;
    let source_run = run.clone();
    let check_run = run;
    let source_binding = binding.clone();
    let check_binding = binding;
    let (keepalive, stream) = EventStream::channel(1).expect("fixed capacity");
    let stream = stream
        .with_guard(keepalive)
        .with_source(move || {
            let mut state = source_state.lock().map_err(|_| io::ErrorKind::Other)?;
            if state.next_poll.is_some_and(|next| Instant::now() < next) {
                return Ok(None);
            }
            let (user, record) = snapshot(&source_runtime, &source_request, &source_run)
                .map_err(|_| io::ErrorKind::PermissionDenied)?;
            if task_output_stream::binding(&user).as_ref() != Some(&source_binding) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let event = state.next(&source_run, &record, |task, cursor| {
                task_output_stream::page(&source_runtime, &user, task, cursor)
                    .map_err(|_| io::ErrorKind::PermissionDenied.into())
            })?;
            state.next_poll = if event.is_none() {
                Some(Instant::now() + Duration::from_secs(1))
            } else {
                None
            };
            Ok(event)
        })
        .with_delivery_check(move || {
            let Ok((user, record)) = snapshot(&check_runtime, &check_request, &check_run) else {
                return false;
            };
            if task_output_stream::binding(&user).as_ref() != Some(&check_binding) {
                return false;
            }
            let Ok(state) = check_state.lock() else {
                return false;
            };
            if let Some(expected) = &state.terminal_snapshot {
                return &record == expected;
            }
            if let Some(task) = &state.delivery_task {
                if !tasks(&record).is_ok_and(|tasks| tasks.iter().any(|(id, _)| id == task)) {
                    return false;
                }
                return task_output_stream::page(&check_runtime, &user, task, i64::MAX).is_ok();
            }
            true
        });
    match stream.with_deadline(SystemTime::now() + Duration::from_secs(900)) {
        Ok(s) => Outgoing::Events(s),
        Err(_) => failure(503, "stream_unavailable").into(),
    }
}
#[derive(Default)]
struct State {
    status: Option<Value>,
    logs: Vec<Value>,
    stories: Option<Value>,
    cursors: BTreeMap<String, i64>,
    round_robin: usize,
    next_poll: Option<Instant>,
    delivery_task: Option<String>,
    terminal_snapshot: Option<Object>,
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn frame(name: &str, value: &Value) -> io::Result<Event> {
    Event::json_with_limit(Some(name), None, value, 2 * 1024 * 1024).map_err(|_| invalid())
}
fn tasks(record: &Object) -> io::Result<Vec<(String, Value)>> {
    let Some(Value::Array(stories)) = record.get("story_results") else {
        return Err(invalid());
    };
    if stories.len() > 1000 {
        return Err(invalid());
    }
    let mut tasks = Vec::new();
    for story in stories {
        let Value::Object(story) = story else {
            return Err(invalid());
        };
        if let Some(Value::String(task)) = story.get("task_id")
            && !task.is_empty()
            && !tasks.iter().any(|(id, _)| id == task)
        {
            tasks.push((
                task.clone(),
                story.get("story_id").cloned().unwrap_or(Value::Null),
            ));
        }
    }
    Ok(tasks)
}
impl State {
    fn next(
        &mut self,
        run: &str,
        record: &Object,
        mut output: impl FnMut(&str, i64) -> io::Result<Object>,
    ) -> io::Result<Option<Event>> {
        self.delivery_task = None;
        self.terminal_snapshot = None;
        let status = record.get("status").ok_or_else(invalid)?;
        if self.status.as_ref() != Some(status) {
            self.status = Some(status.clone());
            return frame(
                "status",
                &Value::Object(Object::from([
                    ("run_id".into(), Value::String(run.into())),
                    ("status".into(), status.clone()),
                ])),
            )
            .map(Some);
        }
        let Some(Value::Array(logs)) = record.get("logs") else {
            return Err(invalid());
        };
        if !logs.starts_with(&self.logs) {
            return Err(invalid());
        }
        if let Some(log) = logs.get(self.logs.len()) {
            self.logs.push(log.clone());
            return frame("log", log).map(Some);
        }
        let stories = record.get("story_results").ok_or_else(invalid)?;
        if self.stories.as_ref() != Some(stories) {
            self.stories = Some(stories.clone());
            return frame("story", stories).map(Some);
        }
        let tasks = tasks(record)?;
        let mut all_terminal = true;
        for offset in 0..tasks.len() {
            let index = (self.round_robin + offset) % tasks.len();
            let (task, story) = &tasks[index];
            let cursor = *self.cursors.get(task).unwrap_or(&0);
            let mut page = output(task, cursor)?;
            let Some(Value::Array(mut chunks)) = page.remove("outputs") else {
                return Err(invalid());
            };
            if chunks.len() > 1 {
                return Err(invalid());
            }
            all_terminal &= matches!(page.get("status"),Some(Value::String(s)) if matches!(s.as_str(),"completed"|"failed"|"cancelled"));
            if let Some(value) = chunks.pop() {
                let Value::Object(chunk) = value else {
                    return Err(invalid());
                };
                let Some(Value::Number(n)) = chunk.get("cursor") else {
                    return Err(invalid());
                };
                let next = n.as_str().parse::<i64>().map_err(|_| invalid())?;
                if next <= cursor {
                    return Err(invalid());
                }
                if self.cursors.len() >= 4096 && !self.cursors.contains_key(task) {
                    return Err(invalid());
                }
                self.cursors.insert(task.clone(), next);
                self.round_robin = index + 1;
                self.delivery_task = Some(task.clone());
                let mut data = Object::from([
                    ("task_id".into(), Value::String(task.clone())),
                    ("story_id".into(), story.clone()),
                    ("cursor".into(), next.into()),
                ]);
                for key in ["output", "timestamp", "event"] {
                    data.insert(key.into(), chunk.get(key).cloned().unwrap_or(Value::Null));
                }
                return frame("output", &Value::Object(data)).map(Some);
            }
        }
        if all_terminal
            && matches!(status,Value::String(s) if matches!(s.as_str(),"completed"|"failed"|"cancelled"))
        {
            self.terminal_snapshot = Some(record.clone());
            return frame(
                "done",
                &Value::Object(Object::from([
                    ("run_id".into(), Value::String(run.into())),
                    ("status".into(), status.clone()),
                ])),
            )
            .map(|e| Some(e.close_stream()));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record() -> Object {
        let Value::Object(v)=json::parse(r#"{"status":"completed","logs":[{"message":"log"}],"story_results":[{"story_id":"s","task_id":"task"}]}"#).unwrap()else{panic!()};
        v
    }
    #[test]
    fn drains_terminal_output_and_detects_rewritten_history() {
        let mut state = State::default();
        let record = record();
        for expected in ["status", "log", "story"] {
            let event = state
                .next("run", &record, |_, _| panic!())
                .unwrap()
                .unwrap();
            assert!(
                std::str::from_utf8(event.as_bytes())
                    .unwrap()
                    .starts_with(&format!("event: {expected}\n"))
            );
        }
        let event=state.next("run",&record,|_,cursor|{
   assert_eq!(cursor,0);
   let Value::Object(v)=json::parse(r#"{"status":"completed","outputs":[{"cursor":1,"output":"persisted","timestamp":"now"}]}"#).unwrap()else{panic!()};Ok(v)
  }).unwrap().unwrap();
        assert!(
            std::str::from_utf8(event.as_bytes())
                .unwrap()
                .contains("persisted")
        );
        let event = state
            .next("run", &record, |_, cursor| {
                assert_eq!(cursor, 1);
                Ok(Object::from([
                    ("status".into(), Value::String("completed".into())),
                    ("outputs".into(), Value::Array(vec![])),
                ]))
            })
            .unwrap()
            .unwrap();
        assert!(
            std::str::from_utf8(event.as_bytes())
                .unwrap()
                .starts_with("event: done\n")
        );
        let mut modified = record;
        modified.insert("logs".into(), Value::Array(vec![]));
        assert!(state.next("run", &modified, |_, _| panic!()).is_err());
    }
    #[test]
    fn active_child_prevents_premature_done() {
        let mut state = State::default();
        let record = record();
        for _ in 0..3 {
            state.next("run", &record, |_, _| panic!()).unwrap();
        }
        assert!(
            state
                .next("run", &record, |_, _| Ok(Object::from([
                    ("status".into(), Value::String("running".into())),
                    ("outputs".into(), Value::Array(vec![]))
                ])))
                .unwrap()
                .is_none()
        );
    }
}
