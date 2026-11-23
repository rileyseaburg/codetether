//! Authenticated, demand-driven SSE over durable output cursors.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::Error,
    execution_rest::{access_failure, failure},
    task_output,
};
use crate::{
    http::{
        Outgoing, Request, Response,
        events::{Event, EventStream},
    },
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/tasks/")?
            .strip_suffix("/output/stream")?,
    )
}
impl<A: Authenticate + Send + Sync + 'static> Runtime<A> {
    /// Owned runtime dispatch lets a stream reverify credentials and authority.
    pub fn respond_shared(self: &Arc<Self>, request: Request, now: &Timestamp) -> Outgoing {
        if super::monitor_export_http::recognizes(request.path()) { return super::monitor_export_http::handle(self,request); }
        if request.path()==super::monitor_stream::PATH { return super::monitor_stream::handle(self,request,now); }
        if super::workspace_stream::route(request.path()).is_some() { return super::workspace_stream::handle(self,request); }
        if super::ralph_stream::route(request.path()).is_some() { return super::ralph_stream::handle(self,request); }
        if matches!(request.path(), "/v1/a2a" | "/a2a/jsonrpc") {
            return super::a2a_stream::handle(self, request, now);
        }
        let Some(task) = route(request.path()) else {
            return self.respond(request, now);
        };
        let identity = match self.authentication.authenticate(&request) {
            Ok(v) => v,
            Err(e) => return access_failure(e).into(),
        };
        let user = match identity.verify() {
            Ok(v) => v,
            Err(e) => return access_failure(e).into(),
        };
        let binding = match binding(&user) {
            Some(v) => v,
            None => return failure(403, "tenant_identity_required").into(),
        };
        if request.method != "GET" {
            let mut r = failure(405, "method_not_allowed");
            r.headers.push(("Allow".into(), "GET".into()));
            return r.into();
        }
        let Some(cursor) = cursor(&request) else {
            return failure(422, "invalid_output_cursor").into();
        };
        if let Err(r) = page(self, &user, &task, cursor) {
            return r.into();
        }
        let request = Arc::new(request);
        let check_request = Arc::clone(&request);
        let check_runtime = Arc::clone(self);
        let check_binding = binding.clone();
        let check_task = task.clone();
        let runtime = Arc::clone(self);
        let state = Mutex::new((cursor, Instant::now()));
        let (keepalive, stream) = EventStream::channel(1).expect("fixed capacity");
        let stream = stream.with_guard(keepalive).with_source(move || {
            let mut state = state.lock().map_err(|_| io::ErrorKind::Other)?;
            if Instant::now() < state.1 {
                return Ok(None);
            }
            let identity = runtime
                .authentication
                .authenticate(&request)
                .map_err(|_| io::ErrorKind::PermissionDenied)?;
            let user = identity
                .verify()
                .map_err(|_| io::ErrorKind::PermissionDenied)?;
            if crate::postgres::task_output_stream::binding(&user).as_ref() != Some(&binding) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let page = page(&runtime, &user, &task, state.0)
                .map_err(|_| io::ErrorKind::PermissionDenied)?;
            let (event, next) = frame(&task, page, state.0)?;
            state.0 = next;
            state.1 = Instant::now()
                + if event.is_some() {
                    Duration::ZERO
                } else {
                    Duration::from_secs(1)
                };
            Ok(event)
        });
        let stream = stream.with_delivery_check(move || {
            let Ok(identity) = check_runtime.authentication.authenticate(&check_request) else {
                return false;
            };
            let Ok(user) = identity.verify() else {
                return false;
            };
            crate::postgres::task_output_stream::binding(&user).as_ref() == Some(&check_binding)
                && page(&check_runtime, &user, &check_task, i64::MAX).is_ok()
        });
        match stream.with_deadline(SystemTime::now() + Duration::from_secs(900)) {
            Ok(stream) => Outgoing::Events(stream),
            Err(_) => failure(503, "output_stream_unavailable").into(),
        }
    }
}
pub(super) fn binding(user: &Object) -> Option<(String, String)> {
    match (user.get("user_id"), user.get("tenant_id")) {
        (Some(Value::String(id)), Some(Value::String(tenant)))
            if !id.is_empty() && !tenant.is_empty() =>
        {
            Some((id.clone(), tenant.clone()))
        }
        _ => None,
    }
}
pub(super) fn page<A: Authenticate>(
    runtime: &Runtime<A>,
    user: &Object,
    task: &str,
    cursor: i64,
) -> Result<Object, Response> {
    let (_, tenant) = binding(user).ok_or_else(|| failure(403, "tenant_identity_required"))?;
    match task_output::read_one(&runtime.database, &tenant, task, cursor, |resource| {
        let input = build_input(user, "tasks:read", resource, &runtime.roles)
            .map_err(|_| Error::Forbidden)?;
        match runtime.opa.evaluate(Rule::Access, &input) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::Forbidden),
            Err(_) => Err(Error::Unavailable),
        }
    }) {
        Ok(Some(page)) => Ok(page),
        Ok(None) => Err(failure(404, "task_not_found")),
        Err(Error::Forbidden) => Err(failure(403, "forbidden")),
        Err(_) => Err(failure(503, "output_unavailable")),
    }
}
fn cursor(request: &Request) -> Option<i64> {
    if !request.body.is_empty() {
        return None;
    }
    let parse = |v: &str| {
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            v.parse::<i64>().ok()
        }
    };
    let query = match request.target.split_once('?') {
        Some((_, q)) => parse(q.strip_prefix("since=")?)?,
        None => 0,
    };
    let mut headers = request.header_values("last-event-id");
    let value = match headers.next() {
        Some(raw) => parse(std::str::from_utf8(raw).ok()?)?,
        None => query,
    };
    if headers.next().is_some() {
        None
    } else {
        Some(value)
    }
}
fn frame(task: &str, mut page: Object, cursor: i64) -> io::Result<(Option<Event>, i64)> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let Some(Value::Array(mut output)) = page.remove("outputs") else {
        return Err(invalid());
    };
    if output.len() > 1 {
        return Err(invalid());
    }
    if let Some(value) = output.pop() {
        let Value::Object(row) = &value else {
            return Err(invalid());
        };
        let Some(Value::Number(n)) = row.get("cursor") else {
            return Err(invalid());
        };
        let next = n.as_str().parse::<i64>().map_err(|_| invalid())?;
        if next <= cursor {
            return Err(invalid());
        }
        let event = Event::json_with_limit(
            Some("output"),
            Some(&next.to_string()),
            &value,
            2 * 1024 * 1024,
        )
        .map_err(|_| invalid())?;
        return Ok((Some(event), next));
    }
    let Some(Value::String(status)) = page.remove("status") else {
        return Err(invalid());
    };
    if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
        let event = Event::json(
            Some("done"),
            None,
            &Value::Object(Object::from([
                ("task_id".into(), Value::String(task.into())),
                ("status".into(), Value::String(status)),
                ("next_cursor".into(), Value::from(cursor)),
            ])),
        )
        .map_err(|_| invalid())?
        .close_stream();
        Ok((Some(event), cursor))
    } else {
        Ok((None, cursor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;

    #[test]
    fn reconnect_cursor_is_strict_and_header_takes_precedence() {
        let mut request = Request {
            method: "GET".into(),
            target: "/output?since=3".into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        assert_eq!(cursor(&request), Some(3));
        request.headers.push(Header {
            name: "Last-Event-ID".into(),
            value: b"7".to_vec(),
        });
        assert_eq!(cursor(&request), Some(7));
        for invalid in ["", "-1", "+1", " 1", "1.0", "9223372036854775808"] {
            request.headers[0].value = invalid.as_bytes().to_vec();
            assert_eq!(cursor(&request), None, "{invalid}");
        }
        request.headers[0].value = b"7".to_vec();
        request.headers.push(request.headers[0].clone());
        assert_eq!(cursor(&request), None);
        request.headers.clear();
        request.target = "/output?since=3&since=4".into();
        assert_eq!(cursor(&request), None);
        request.target = "/output".into();
        assert_eq!(cursor(&request), Some(0));
        request.body.push(b'x');
        assert_eq!(cursor(&request), None);
    }
}
