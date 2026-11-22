//! Read-only reconciliation of the verified worker's latest recorded run.
use super::{Session, Transaction, execution_claim::Error, usage::Config};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier, WorkerIdentity},
    http::{Request, Response},
    json::{self, Object, Value},
};
pub fn read(config: &Config, worker: &WorkerIdentity, task: &str) -> Result<Option<Object>, Error> {
    if task.is_empty() || task.len() > 1024 || worker.id.is_empty() || worker.tenant.is_empty() {
        return Err(Error::Invalid);
    }
    let mut connection = Session::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    let result = connection
        .query(
            include_str!("../../sql/read_worker_run.sql"),
            &[Some(task), Some(&worker.tenant), Some(&worker.id)],
        )
        .map_err(|_| Error::Unavailable)?;
    if result.transaction != Transaction::Idle
        || result.columns.len() != 1
        || result.rows.len() > 1
        || !matches!(result.command.as_str(), "SELECT 0" | "SELECT 1")
    {
        return Err(Error::Unavailable);
    }
    match result.rows.as_slice() {
        [] => Ok(None),
        [row] => match row.as_slice() {
            [Some(raw)] => match json::parse(raw) {
                Ok(Value::Object(receipt)) => Ok(Some(receipt)),
                _ => Err(Error::Unavailable),
            },
            _ => Err(Error::Unavailable),
        },
        _ => Err(Error::Unavailable),
    }
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/tasks/")?
            .strip_suffix("/run")?,
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
) -> Option<Response> {
    let task = route(request.path())?;
    let worker = match identity.verify_worker() {
        Ok(worker) if !worker.id.is_empty() && !worker.tenant.is_empty() => worker,
        Ok(_) | Err(worker_sync::Error::Unauthenticated) => {
            return Some(failure(401, "unauthenticated"));
        }
        Err(worker_sync::Error::Forbidden) => return Some(failure(403, "forbidden")),
        Err(_) => return Some(failure(503, "identity_unavailable")),
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return Some(response);
    }
    Some(match read(config, &worker, &task) {
        Ok(Some(receipt)) => no_store(Response::json(200, &Value::Object(receipt))),
        Ok(None) => failure(404, "worker_run_not_found"),
        Err(Error::Invalid) => failure(422, "invalid_run_request"),
        Err(_) => failure(503, "worker_run_unavailable"),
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
