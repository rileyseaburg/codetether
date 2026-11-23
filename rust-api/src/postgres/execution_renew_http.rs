//! Lease renewal uses verified workload identity and the existing run ID.
use super::{execution_claim::Error, execution_renew, usage::Config};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier},
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
};
pub const WORKER_PATH: &str = "/v1/worker/tasks/heartbeat-extended";
pub fn recognizes(path: &str) -> bool {
    matches!(
        path,
        WORKER_PATH | "/v1/worker/tasks/heartbeat" | "/v1/worker/tasks/heartbeat/extended"
    ) || route(path).is_some()
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/tasks/")?
            .strip_suffix("/renew")?,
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
        return Some(failure(422, "unexpected_renewal_parameters"));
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
    if request.body.len() > 1024 * 1024 {
        return Some(failure(413, "renewal_too_large"));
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
            _ => return Some(failure(422, "invalid_renewal")),
        }
    };
    if let Some(claimed) = body.get("worker_id")
        && claimed != &Value::String(worker.id.clone())
    {
        return Some(failure(403, "worker_mismatch"));
    }
    let body_task = match body.get("task_id") {
        None => None,
        Some(Value::String(task)) => Some(task.as_str()),
        _ => return Some(failure(422, "invalid_task_id")),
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
    if body.contains_key("lease_seconds") && body.contains_key("lease_extension_seconds") {
        return Some(failure(422, "ambiguous_lease"));
    }
    let lease = match body
        .get("lease_seconds")
        .or_else(|| body.get("lease_extension_seconds"))
    {
        None => 600,
        Some(Value::Number(raw)) => match raw.as_str().parse::<u32>() {
            Ok(seconds) if (1..=3600).contains(&seconds) => seconds,
            _ => return Some(failure(422, "invalid_lease")),
        },
        _ => return Some(failure(422, "invalid_lease")),
    };
    let Some(Value::String(run)) = body.get("run_id") else {
        return Some(failure(422, "run_id_required"));
    };
    let checkpoint = match (body.get("checkpoint_seq"), body.get("checkpoint")) {
        (None | Some(Value::Null), None | Some(Value::Null)) => None,
        (Some(Value::Number(sequence)), Some(Value::Object(data))) => {
            let Ok(sequence) = sequence.as_str().parse::<i32>() else {
                return Some(failure(422, "invalid_checkpoint"));
            };
            Some(execution_renew::Checkpoint { sequence, data })
        }
        _ => return Some(failure(422, "invalid_checkpoint")),
    };
    let progress = match execution_renew::Progress::parse(&body) {
        Ok(progress) => progress,
        Err(_) => return Some(failure(422, "invalid_progress")),
    };
    Some(
        match execution_renew::renew_with_update(
            database,
            &worker,
            task,
            run,
            lease,
            now,
            &execution_renew::Update {
                checkpoint: checkpoint.as_ref(),
                progress: progress.as_ref(),
            },
        ) {
            Ok(receipt) => no_store(Response::json(200, &Value::Object(receipt))),
            Err(Error::Invalid) => failure(422, "invalid_renewal"),
            Err(Error::Forbidden) => failure(403, "forbidden"),
            Err(Error::Conflict) => failure(409, "renewal_conflict"),
            Err(Error::Unavailable) => failure(503, "renewal_unavailable"),
            Err(Error::OutcomeUnknown) => failure(503, "renewal_outcome_unknown"),
        },
    )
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
