//! Live monitor SSE with durable replay and fresh authorization at delivery.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{access_failure, failure},
    loop_http::Services,
    monitor_events,
    monitor_http::authorize,
};
use crate::{
    http::{
        Outgoing, Request, Response,
        events::{Event, EventStream},
    },
    json::{Object, Value},
    timestamp::Timestamp,
};
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
pub const PATH: &str = "/v1/monitor/stream";
fn scope<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
) -> Result<(String, String), Response> {
    let identity = runtime
        .authentication
        .authenticate(request)
        .map_err(access_failure)?;
    authorize(
        &identity,
        &Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        },
        "monitor:read",
    )
    .map_err(error)
}
fn error(e: Error) -> Response {
    failure(
        match e {
            Error::Invalid => 422,
            Error::Forbidden => 403,
            _ => 503,
        },
        "monitor_stream_unavailable",
    )
}
fn read<A: Authenticate>(
    runtime: &Runtime<A>,
    request: &Request,
    binding: &(String, String),
    after: Option<i64>,
) -> Result<monitor_events::Page, Response> {
    monitor_events::read(&runtime.database, &binding.0, after, |_| {
        if scope(runtime, request).map_err(|_| Error::Forbidden)? != *binding {
            return Err(Error::Forbidden);
        }
        Ok(())
    })
    .map_err(error)?
    .ok_or_else(|| failure(404, "tenant_not_found"))
}
fn cursor(request: &Request) -> Result<Option<i64>, ()> {
    if request.target != PATH || !request.body.is_empty() {
        return Err(());
    }
    let mut headers = request.header_values("last-event-id");
    let result = if let Some(raw) = headers.next() {
        let s = std::str::from_utf8(raw).map_err(|_| ())?;
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        Some(s.parse().map_err(|_| ())?)
    } else {
        None
    };
    if headers.next().is_some() {
        return Err(());
    }
    Ok(result)
}
pub fn handle<A: Authenticate + Send + Sync + 'static>(
    runtime: &Arc<Runtime<A>>,
    request: Request,
    now: &Timestamp,
) -> Outgoing {
    let binding = match scope(runtime, &request) {
        Ok(b) => b,
        Err(r) => return r.into(),
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r.into();
    }
    let after = match cursor(&request) {
        Ok(c) => c,
        Err(()) => return failure(422, "invalid_monitor_cursor").into(),
    };
    let initial = match read(runtime, &request, &binding, after) {
        Ok(p) => p,
        Err(r) => return r.into(),
    };
    let position = after.unwrap_or(initial.head);
    let connected = match Event::json(
        None,
        Some(&position.to_string()),
        &Value::Object(Object::from([
            ("type".into(), Value::String("connected".into())),
            ("timestamp".into(), Value::String(now.isoformat())),
        ])),
    ) {
        Ok(e) => e,
        Err(_) => return failure(503, "monitor_stream_unavailable").into(),
    };
    let runtime = Arc::clone(runtime);
    let request = Arc::new(request);
    let delivery_runtime = Arc::clone(&runtime);
    let delivery_request = Arc::clone(&request);
    let delivery_binding = binding.clone();
    let state = Mutex::new((position, Instant::now()));
    let (guard, stream) = EventStream::channel(1).expect("fixed capacity");
    let stream = stream
        .with_guard(guard)
        .with_prefix(vec![connected])
        .expect("one bounded connection frame")
        .with_source(move || {
            let mut state = state.lock().map_err(|_| io::ErrorKind::Other)?;
            if Instant::now() < state.1 {
                return Ok(None);
            }
            let page = read(&runtime, &request, &binding, Some(state.0))
                .map_err(|_| io::ErrorKind::PermissionDenied)?;
            let Some(event) = page.event else {
                state.1 = Instant::now() + Duration::from_secs(1);
                return Ok(None);
            };
            let Some(Value::Number(id)) = event.get("cursor") else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            let next = id
                .as_str()
                .parse::<i64>()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            let name = match event.get("event_name") {
                Some(Value::String(s)) if s == "message" => None,
                Some(Value::String(s)) if s == "agent_status" => Some(s.as_str()),
                _ => return Err(io::ErrorKind::InvalidData.into()),
            };
            let payload = event.get("payload").ok_or(io::ErrorKind::InvalidData)?;
            let frame = Event::json_with_limit(name, Some(id.as_str()), payload, 2097152)
                .map_err(|_| io::ErrorKind::InvalidData)?;
            state.0 = next;
            state.1 = Instant::now();
            Ok(Some(frame))
        })
        .with_delivery_check(move || {
            read(
                &delivery_runtime,
                &delivery_request,
                &delivery_binding,
                None,
            )
            .is_ok()
        });
    match stream.with_deadline(SystemTime::now() + Duration::from_secs(900)) {
        Ok(s) => Outgoing::Events(s),
        Err(_) => failure(503, "monitor_stream_unavailable").into(),
    }
}
