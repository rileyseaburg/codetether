//! Worker output ingestion and user-authorized cursor replay.
use super::{
    execution_claim::Error,
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
    task_output::{self, Chunk},
};
use crate::{
    conversations::worker_sync,
    http::{Request, Response},
    json::{self, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};

pub fn route(path: &str) -> Option<String> {
    let tail = path.strip_prefix("/v1/agent/tasks/")?;
    crate::conversations::worker_sync_http::segment(
        tail.strip_suffix("/output")
            .or_else(|| tail.strip_suffix("/actions"))?,
    )
}
pub fn handle(
    request: &Request,
    identity: &(impl IdentityVerifier + worker_sync::IdentityVerifier),
    services: Services<'_>,
    now: &Timestamp,
) -> Option<Response> {
    let task = route(request.path())?;
    if request.path().ends_with("/actions") && request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return Some(response);
    }
    Some(match request.method.as_str() {
        "POST" => write(request, identity, services, &task, now),
        "GET" => read(request, identity, services, &task),
        _ => {
            let mut response = failure(405, "method_not_allowed");
            response.headers.push(("Allow".into(), "GET, POST".into()));
            response
        }
    })
}
fn write(
    request: &Request,
    identity: &impl worker_sync::IdentityVerifier,
    services: Services<'_>,
    task: &str,
    now: &Timestamp,
) -> Response {
    let worker = match identity.verify_worker() {
        Ok(worker) => worker,
        Err(worker_sync::Error::Unauthenticated) => return failure(401, "unauthenticated"),
        Err(worker_sync::Error::Forbidden) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "identity_unavailable"),
    };
    if request.target.contains('?') {
        return failure(422, "unexpected_output_parameters");
    }
    let headers: Vec<_> = request.header_values("x-worker-id").collect();
    if headers.len() > 1 {
        return failure(422, "invalid_worker_header");
    }
    if headers.first().is_some_and(|v| *v != worker.id.as_bytes()) {
        return failure(403, "worker_mismatch");
    }
    if request.body.len() > 256 * 1024 {
        return failure(413, "output_too_large");
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() > 1
        || types.first().is_some_and(|v| {
            std::str::from_utf8(v).map_or(true, |v| {
                !v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
        })
    {
        return failure(415, "unsupported_media_type");
    }
    let body = match std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    {
        Some(Value::Object(v)) => v,
        _ => return failure(422, "invalid_output"),
    };
    if body
        .get("worker_id")
        .is_some_and(|v| v != &Value::String(worker.id.clone()))
    {
        return failure(403, "worker_mismatch");
    }
    let (Some(Value::String(run)), Some(Value::String(output))) =
        (body.get("run_id"), body.get("output"))
    else {
        return failure(422, "invalid_output");
    };
    let event = match body.get("event") {
        None | Some(Value::Null) => None,
        Some(Value::Object(v)) => Some(v),
        _ => return failure(422, "invalid_output_event"),
    };
    match task_output::append(
        services.database,
        &worker,
        task,
        Chunk { run, output, event },
        now,
    ) {
        Ok(receipt) => no_store(Response::json(200, &Value::Object(receipt))),
        Err(e) => error(e),
    }
}
fn read(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    task: &str,
) -> Response {
    let user = match identity.verify() {
        Ok(v) => v,
        Err(e) => return access_failure(e),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return failure(403, "tenant_required");
    };
    let since = match cursor(request) {
        Some(v) => v,
        None => return failure(422, "invalid_output_cursor"),
    };
    let result = task_output::read(services.database, tenant, task, since, |resource| {
        let input = build_input(&user, "tasks:read", resource, services.roles)
            .map_err(|_| Error::Forbidden)?;
        match services.opa.evaluate(Rule::Access, &input) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::Forbidden),
            Err(_) => Err(Error::Unavailable),
        }
    });
    match result {
        Ok(Some(mut page)) => {
            let only = request.path().ends_with("/actions");
            if crate::workspace_events::actions::add_page(&mut page, since, only).is_err() && only {
                return failure(503, "action_page_unavailable");
            }
            no_store(Response::json(200, &Value::Object(page)))
        }
        Ok(None) => failure(404, "task_not_found"),
        Err(e) => error(e),
    }
}
fn cursor(request: &Request) -> Option<i64> {
    if !request.body.is_empty() {
        return None;
    }
    let Some((_, query)) = request.target.split_once('?') else {
        return Some(0);
    };
    let raw = query.strip_prefix("since=")?;
    if raw.is_empty() || !raw.bytes().all(|v| v.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}
fn error(error: Error) -> Response {
    match error {
        Error::Invalid => failure(422, "invalid_output"),
        Error::Forbidden => failure(403, "forbidden"),
        Error::Conflict => failure(409, "output_conflict"),
        Error::Unavailable => failure(503, "output_unavailable"),
        Error::OutcomeUnknown => failure(503, "output_outcome_unknown"),
    }
}
