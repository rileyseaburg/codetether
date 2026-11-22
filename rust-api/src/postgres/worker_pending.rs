//! Durable discovery of fresh tasks after a notification gap.
use super::{
    Session, Transaction,
    conversations::Database,
    execution_claim::{Error, command, one, rows},
    usage::Config,
};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier, WorkerIdentity},
    execution::AgentTask,
    http::{Request, Response},
    json::{self, Object, Value},
    timestamp::Timestamp,
    workers,
};
pub const PATH: &str = "/v1/worker/tasks/pending";

pub fn read(config: &Config, worker: &WorkerIdentity, now: &Timestamp) -> Result<Value, Error> {
    if worker.id.is_empty() || worker.tenant.is_empty() {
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
    if one(&mut connection, "SELECT jsonb_build_object('worker_id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 AND status='active' FOR SHARE", &[Some(&worker.id),Some(&worker.tenant)])?.is_none() {
        return Err(Error::Forbidden);
    }
    let candidates = rows(
        &mut connection,
        include_str!("../../sql/worker_pending_tasks.sql"),
        &[Some(&worker.id), Some(&worker.tenant), Some(&now.isoformat())],
    )?;
    let mut more = candidates.len() > 100;
    let profiles = Database::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    )
    .map_err(|_| Error::Unavailable)?;
    let mut tasks = Vec::new();
    let mut bytes = 0usize;
    for row in candidates.into_iter().take(100) {
        let task = AgentTask::from_row(&row, now).map_err(|_| Error::Unavailable)?;
        let scoped = workers::scope_task(
            &task.notification_value(),
            &worker.tenant,
            |tenant, slug| profiles.worker_profile(tenant, slug),
        )
        .map_err(|_| Error::Unavailable)?;
        bytes += json::encode(scoped.value()).len();
        if bytes > 1024 * 1024 {
            if tasks.is_empty() {
                return Err(Error::Unavailable);
            }
            more = true;
            break;
        }
        tasks.push(scoped.value().clone());
    }
    // Read-only transaction; explicit rollback releases the registration lock.
    command(&mut connection, "ROLLBACK", Transaction::Idle)?;
    Ok(Value::Object(Object::from([
        ("tasks".into(), Value::Array(tasks)),
        ("has_more".into(), Value::Bool(more)),
    ])))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    now: &Timestamp,
) -> Response {
    let worker = match identity.verify_worker() {
        Ok(worker) => worker,
        Err(worker_sync::Error::Unauthenticated) => return failure(401, "unauthenticated"),
        Err(worker_sync::Error::Forbidden) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "identity_unavailable"),
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    if request.target.contains('?') || !request.body.is_empty() {
        return failure(422, "unexpected_queue_parameters");
    }
    match read(config, &worker, now) {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(Error::Invalid) => failure(401, "invalid_worker_identity"),
        Err(Error::Forbidden) => failure(403, "worker_not_registered"),
        Err(_) => failure(503, "queue_unavailable"),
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
