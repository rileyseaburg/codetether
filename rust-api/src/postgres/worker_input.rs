//! Task input retrieval fenced by current worker ownership and execution lease.
use super::{
    Session, Transaction,
    conversations::Database,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    conversations::{
        session_listing_http::decode,
        worker_sync::{self, IdentityVerifier, WorkerIdentity},
    },
    execution::AgentTask,
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
    workers,
};
pub fn read(
    config: &Config,
    worker: &WorkerIdentity,
    task: &str,
    run: &str,
    now: &Timestamp,
) -> Result<Option<Value>, Error> {
    if [task, run, worker.id.as_str(), worker.tenant.as_str()]
        .iter()
        .any(|s| s.is_empty() || s.len() > 1024 || s.contains('\0'))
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
    // Match the worker-first lock order used by claims and unregistration.
    if one(&mut connection, "SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 AND status='active' FOR SHARE", &[Some(&worker.id), Some(&worker.tenant)])?.is_none() {
        return Ok(None);
    }
    let Some(mut receipt) = one(
        &mut connection,
        include_str!("../../sql/read_worker_input.sql"),
        &[
            Some(task),
            Some(&worker.tenant),
            Some(&worker.id),
            Some(run),
            Some(&now.isoformat()),
        ],
    )?
    else {
        return Ok(None);
    };
    let Some(Value::Object(row)) = receipt.remove("task") else {
        return Err(Error::Unavailable);
    };
    let task = AgentTask::from_row(&row, now).map_err(|_| Error::Unavailable)?;
    let profiles = Database::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    let scoped = workers::scope_task(
        &task.notification_value(),
        &worker.tenant,
        |tenant, slug| profiles.worker_profile(tenant, slug),
    )
    .map_err(|_| Error::Unavailable)?;
    receipt.insert("task".into(), scoped.value().clone());
    let value = Value::Object(receipt);
    if json::encode(&value).len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    Ok(Some(value))
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/tasks/")?
            .strip_suffix("/input")?,
    )
}
fn run_id(target: &str) -> Option<String> {
    let (_, query) = target.split_once('?')?;
    let (key, value) = query.split_once('=')?;
    if key != "run_id" || value.contains('&') {
        return None;
    }
    let value = decode(value)?;
    if value.is_empty() || value.len() > 1024 || value.contains('\0') {
        return None;
    }
    Some(value)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    now: &Timestamp,
) -> Option<Response> {
    let task = route(request.path())?;
    let worker = match identity.verify_worker() {
        Ok(worker) if !worker.id.is_empty() && !worker.tenant.is_empty() => worker,
        Ok(_) => return Some(failure(401, "unauthenticated")),
        Err(worker_sync::Error::Unauthenticated) => return Some(failure(401, "unauthenticated")),
        Err(worker_sync::Error::Forbidden) => return Some(failure(403, "forbidden")),
        Err(_) => return Some(failure(503, "identity_unavailable")),
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return Some(response);
    }
    let Some(run) = run_id(&request.target).filter(|_| request.body.is_empty()) else {
        return Some(failure(422, "invalid_run_id"));
    };
    Some(match read(config, &worker, &task, &run, now) {
        Ok(Some(value)) => no_store(Response::json(200, &value)),
        Ok(None) => failure(404, "leased_input_not_found"),
        Err(Error::Invalid) => failure(422, "invalid_input_request"),
        Err(_) => failure(503, "input_unavailable"),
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
