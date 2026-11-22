//! Discover the verified worker's unfinished runs after process restart.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows},
    usage::Config,
};
use crate::{
    conversations::{
        session_listing_http::decode,
        worker_sync::{self, IdentityVerifier, WorkerIdentity},
    },
    http::{Request, Response},
    json::{self, Object, Value},
};
pub const PATH: &str = "/v1/worker/runs";

pub fn read(config: &Config, worker: &WorkerIdentity, after: &str) -> Result<Value, Error> {
    if worker.id.is_empty()
        || worker.tenant.is_empty()
        || after.len() > 1024
        || after.contains('\0')
    {
        return Err(Error::Invalid);
    }
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    if one(&mut connection, "SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 AND status='active' FOR SHARE", &[Some(&worker.id),Some(&worker.tenant)])?.is_none() { return Err(Error::Forbidden) }
    let candidates = rows(
        &mut connection,
        include_str!("../../sql/list_worker_runs.sql"),
        &[Some(&worker.tenant), Some(&worker.id), Some(after)],
    )?;
    let mut more = candidates.len() > 100;
    let mut runs = Vec::new();
    let mut bytes = 0usize;
    let mut last = None;
    for row in candidates.into_iter().take(100) {
        let Some(Value::String(id)) = row.get("task_id") else {
            return Err(Error::Unavailable);
        };
        let id = id.clone();
        let value = Value::Object(row);
        bytes += json::encode(&value).len();
        if bytes > 1024 * 1024 {
            if runs.is_empty() {
                return Err(Error::Unavailable);
            }
            more = true;
            break;
        }
        last = Some(id);
        runs.push(value);
    }
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    Ok(Value::Object(Object::from([
        ("runs".into(), Value::Array(runs)),
        (
            "next_cursor".into(),
            if more {
                last.map(Value::String).ok_or(Error::Unavailable)?
            } else {
                Value::Null
            },
        ),
    ])))
}
fn cursor(target: &str) -> Option<String> {
    let Some((_, query)) = target.split_once('?') else {
        return Some(String::new());
    };
    let (key, value) = query.split_once('=')?;
    if key != "after" || value.contains('&') {
        return None;
    }
    let value = decode(value)?;
    if value.len() > 1024 || value.contains('\0') {
        return None;
    }
    Some(value)
}
pub fn handle(request: &Request, identity: &impl IdentityVerifier, config: &Config) -> Response {
    let worker = match identity.verify_worker() {
        Ok(worker) if !worker.id.is_empty() && !worker.tenant.is_empty() => worker,
        Ok(_) | Err(worker_sync::Error::Unauthenticated) => return failure(401, "unauthenticated"),
        Err(worker_sync::Error::Forbidden) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "identity_unavailable"),
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let Some(after) = cursor(&request.target).filter(|_| request.body.is_empty()) else {
        return failure(422, "invalid_run_cursor");
    };
    match read(config, &worker, &after) {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(Error::Forbidden) => failure(403, "worker_not_registered"),
        Err(Error::Invalid) => failure(422, "invalid_run_cursor"),
        Err(_) => failure(503, "runs_unavailable"),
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
