//! Durable discovery of fresh tasks after a notification gap.
use super::{
    Transaction,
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
    read_named(config, worker, now, None, None)
}
pub fn read_task(
    config: &Config,
    worker: &WorkerIdentity,
    now: &Timestamp,
    task: &str,
) -> Result<Option<Value>, Error> {
    let Value::Object(mut page) = read_named(config, worker, now, None, Some(task))? else {
        return Err(Error::Unavailable);
    };
    let Some(Value::Array(mut tasks)) = page.remove("tasks") else {
        return Err(Error::Unavailable);
    };
    Ok(tasks.pop())
}
fn read_named(
    config: &Config,
    worker: &WorkerIdentity,
    now: &Timestamp,
    name: Option<&str>,
    task: Option<&str>,
) -> Result<Value, Error> {
    if worker.id.is_empty() || worker.tenant.is_empty() {
        return Err(Error::Invalid);
    }
    let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut connection, "BEGIN", Transaction::InTransaction)?;
    if one(&mut connection, "SELECT jsonb_build_object('worker_id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 AND status='active' AND ($3::text IS NULL OR name=$3) FOR SHARE", &[Some(&worker.id),Some(&worker.tenant),name])?.is_none() {
        return Err(Error::Forbidden);
    }
    let candidates = rows(
        &mut connection,
        include_str!("../../sql/worker_pending_tasks.sql"),
        &[
            Some(&worker.id),
            Some(&worker.tenant),
            Some(&now.isoformat()),
            task,
            Some(crate::queue_order::parameter()),
        ],
    )?;
    let mut more = candidates.len() > 100;
    let profiles = Database::from_config(config).map_err(|_| Error::Unavailable)?;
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
/// The current worker client names its polling agent on the shared task URL.
pub fn is_agent_poll(request: &Request) -> bool {
    request.path() == "/v1/agent/tasks"
        && request.target.split_once('?').is_some_and(|(_, query)| {
            query.split('&').any(|pair| {
                crate::conversations::session_listing_http::decode(
                    pair.split_once('=').map_or(pair, |(key, _)| key),
                )
                .as_deref()
                    == Some("agent_name")
            })
        })
}
fn agent_poll_name(request: &Request) -> Result<String, ()> {
    let mut status = None;
    let mut name = None;
    let query = request.target.split_once('?').ok_or(())?.1;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').ok_or(())?;
        let decode = crate::conversations::session_listing_http::decode;
        let key = decode(key).ok_or(())?;
        let value = decode(value).ok_or(())?;
        match key.as_str() {
            "status" if status.is_none() && value == "pending" => status = Some(value),
            "agent_name"
                if name.is_none()
                    && !value.is_empty()
                    && value.len() <= 512
                    && !value.chars().any(char::is_control) =>
            {
                name = Some(value)
            }
            _ => return Err(()),
        }
    }
    status.ok_or(())?;
    name.ok_or(())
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
    if !request.body.is_empty() {
        return failure(422, "unexpected_queue_parameters");
    }
    let name = if is_agent_poll(request) {
        match agent_poll_name(request) {
            Ok(name) => Some(name),
            Err(()) => return failure(422, "invalid_agent_poll"),
        }
    } else {
        if request.target.contains('?') {
            return failure(422, "unexpected_queue_parameters");
        }
        None
    };
    match read_named(config, &worker, now, name.as_deref(), None) {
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
