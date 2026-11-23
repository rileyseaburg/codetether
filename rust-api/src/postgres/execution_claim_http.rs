//! Worker claims use verified workload identity, never body-supplied ownership.
use super::{
    execution_claim::{self, Error},
    usage::Config,
};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier},
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const RESUME_PATH: &str = "/v1/worker/tasks/resume";
pub const WORKER_PATH: &str = "/v1/worker/tasks/claim";
pub fn recognizes(path: &str) -> bool {
    matches!(path, WORKER_PATH | RESUME_PATH) || route(path).is_some()
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/tasks/")?
            .strip_suffix("/claim")?,
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    database: &Config,
    now: &Timestamp,
) -> Option<Response> {
    if !recognizes(request.path()) {
        return None;
    }
    let resume = request.path() == RESUME_PATH;
    let path_task = route(request.path());
    let worker = match identity.verify_worker() {
        Ok(worker) if !worker.id.is_empty() && !worker.tenant.is_empty() => worker,
        Ok(_) | Err(worker_sync::Error::Unauthenticated) => {
            return Some(failure(401, "unauthenticated"));
        }
        Err(worker_sync::Error::Forbidden) => return Some(failure(403, "forbidden")),
        Err(_) => return Some(failure(503, "identity_unavailable")),
    };
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return Some(response);
    }
    if request.target.contains('?') {
        return Some(failure(422, "unexpected_claim_parameters"));
    }
    let mut headers = request.header_values("x-worker-id");
    if let Some(raw) = headers.next() {
        if headers.next().is_some() || std::str::from_utf8(raw).is_err() {
            return Some(failure(422, "invalid_worker_header"));
        }
        if raw != worker.id.as_bytes() {
            return Some(failure(403, "worker_mismatch"));
        }
    }
    if request.body.len() > 4096 {
        return Some(failure(413, "claim_too_large"));
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() > 1
        || types.first().is_some_and(|raw| {
            std::str::from_utf8(raw).map_or(true, |v| {
                !v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
        })
    {
        return Some(failure(415, "unsupported_media_type"));
    }
    let body = if request.body.is_empty() {
        Object::new()
    } else {
        match std::str::from_utf8(&request.body)
            .ok()
            .and_then(|raw| json::parse(raw).ok())
        {
            Some(Value::Object(body)) => body,
            _ => return Some(failure(422, "invalid_claim")),
        }
    };
    let body_task = match body.get("task_id") {
        None => None,
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control) =>
        {
            Some(s)
        }
        _ => return Some(failure(422, "invalid_task_id")),
    };
    if path_task
        .as_ref()
        .zip(body_task)
        .is_some_and(|(path, body)| path != body)
    {
        return Some(failure(422, "task_id_mismatch"));
    }
    let Some(task) = path_task.as_deref().or(body_task.map(String::as_str)) else {
        return Some(failure(422, "task_id_required"));
    };
    if let Some(claimed) = body.get("worker_id")
        && claimed != &Value::String(worker.id.clone())
    {
        return Some(failure(403, "worker_mismatch"));
    }
    let lease = match body.get("lease_seconds") {
        None => {
            if resume {
                3600
            } else {
                600
            }
        }
        Some(Value::Number(raw)) => match raw.as_str().parse::<u32>() {
            Ok(seconds) if (1..=3600).contains(&seconds) => seconds,
            _ => return Some(failure(422, "invalid_lease")),
        },
        _ => return Some(failure(422, "invalid_lease")),
    };
    let operation = if resume {
        execution_claim::resume
    } else {
        execution_claim::claim
    };
    Some(match operation(database, &worker, task, lease, now) {
        Ok(mut receipt) => {
            if resume {
                receipt.insert("success".into(), Value::Bool(true));
                receipt.insert(
                    "message".into(),
                    Value::String("Task resumed from checkpoint".into()),
                );
            }
            receipt.insert("worker_id".into(), Value::String(worker.id));
            no_store(Response::json(200, &Value::Object(receipt)))
        }
        Err(Error::Invalid) => failure(422, "invalid_claim"),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::Conflict) => failure(409, "claim_conflict"),
        Err(Error::Unavailable) => failure(503, "claim_unavailable"),
        Err(Error::OutcomeUnknown) => failure(503, "claim_outcome_unknown"),
    })
}
fn failure(status: u16, detail: &str) -> Response {
    no_store(Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    ))
}
fn no_store(mut response: Response) -> Response {
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
