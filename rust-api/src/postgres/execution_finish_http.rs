//! HTTP completion is authorized by verified worker identity and durable leases.
use super::{
    execution_claim::Error,
    execution_finish::{self, Completion},
    usage::Config,
};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier},
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const WORKER_PATH: &str = "/v1/worker/tasks/release";
pub fn recognizes(path: &str) -> bool {
    path == WORKER_PATH || route(path).is_some()
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/tasks/")?
            .strip_suffix("/complete")
            .or_else(|| {
                path.strip_prefix("/v1/agent/tasks/")?
                    .strip_suffix("/release")
            })?,
    )
}
pub fn handle<P: crate::execution::store::Publisher>(
    request: &Request,
    identity: &impl IdentityVerifier,
    database: &Config,
    now: &Timestamp,
    publisher: &P,
    job_scopes: &[crate::task_jobs::Scope],
) -> Option<Response> {
    if !recognizes(request.path()) {
        return None;
    }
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
        return Some(failure(422, "unexpected_release_parameters"));
    }
    let mut asserted = request.header_values("x-worker-id");
    if let Some(id) = asserted.next() {
        if asserted.next().is_some() || std::str::from_utf8(id).is_err() {
            return Some(failure(422, "invalid_worker_header"));
        }
        if id != worker.id.as_bytes() {
            return Some(failure(403, "worker_mismatch"));
        }
    }
    if request.body.len() > 2 * 1024 * 1024 {
        return Some(failure(413, "completion_too_large"));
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
    let body = match std::str::from_utf8(&request.body)
        .ok()
        .and_then(|raw| json::parse(raw).ok())
    {
        Some(Value::Object(body)) => body,
        _ => return Some(failure(422, "invalid_completion")),
    };
    if let Some(claimed) = body.get("worker_id")
        && claimed != &Value::String(worker.id.clone())
    {
        return Some(failure(403, "worker_mismatch"));
    }
    let body_task = match string(&body, "task_id") {
        Ok(value) => value,
        Err(()) => return Some(failure(422, "invalid_task_id")),
    };
    if path_task
        .as_deref()
        .zip(body_task)
        .is_some_and(|(path, body)| path != body)
    {
        return Some(failure(422, "task_id_mismatch"));
    }
    let Some(task) = path_task.as_deref().or(body_task) else {
        return Some(failure(422, "task_id_required"));
    };
    let parsed = (|| {
        Ok::<_, ()>(Completion {
            task,
            run: string(&body, "run_id")?.ok_or(())?,
            status: string(&body, "status")?.ok_or(())?,
            result: string(&body, "result")?,
            error: string(&body, "error")?,
        })
    })();
    let Ok(completion) = parsed else {
        return Some(failure(422, "invalid_completion"));
    };
    let session = match string(&body, "session_id") {
        Ok(value) => value,
        Err(()) => return Some(failure(422, "invalid_session_id")),
    };
    let policy = crate::retry::Policy::from_env();
    let release = request.path().ends_with("/release");
    let options = execution_finish::Options {
        retry_policy: release.then_some(&policy),
        session: if release { session } else { None },
        job_scopes,
    };
    let result = execution_finish::complete_and_publish(database, &worker, &completion, now, &options, publisher);
    Some(match result {
        Ok(outcome) => {
            let mut response = no_store(Response::json(200, &Value::Object(outcome.receipt)));
            if outcome.loop_feedback_failed {
                response
                    .headers
                    .push(("X-CodeTether-Loop-Feedback-Errors".into(), "1".into()));
            }
            if outcome.publication.is_err() {
                response
                    .headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            response
        }
        Err(Error::Invalid) => failure(422, "invalid_completion"),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::Conflict) => failure(409, "completion_conflict"),
        Err(Error::Unavailable) => failure(503, "completion_unavailable"),
        Err(Error::OutcomeUnknown) => failure(503, "completion_outcome_unknown"),
    })
}
fn string<'a>(body: &'a Object, key: &str) -> Result<Option<&'a str>, ()> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        _ => Err(()),
    }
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
