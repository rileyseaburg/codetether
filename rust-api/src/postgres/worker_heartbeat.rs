//! Persist heartbeats only for the verified worker's tenant-owned registration.
use super::{Session, Transaction, usage::Config};
use crate::{
    conversations::worker_sync::{Error, IdentityVerifier},
    http::{Request, Response},
    json::{Object, Value},
    timestamp::Timestamp,
};

pub fn route(path: &str) -> Option<String> {
    let raw = path
        .strip_prefix("/v1/agent/workers/")?
        .strip_suffix("/heartbeat")?;
    crate::conversations::worker_sync_http::segment(raw)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    now: &Timestamp,
) -> Option<Response> {
    let requested = route(request.path())?;
    let worker = match identity.verify_worker() {
        Ok(worker) => worker,
        Err(error) => {
            return Some(failure(
                match error {
                    Error::Unauthenticated => 401,
                    Error::Forbidden => 403,
                    _ => 503,
                },
                "worker_identity_unavailable",
            ));
        }
    };
    if worker.id.is_empty() || worker.tenant.is_empty() {
        return Some(failure(401, "invalid_worker_identity"));
    }
    if worker.id != requested {
        return Some(failure(403, "worker_mismatch"));
    }
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return Some(response);
    }
    let result = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| "heartbeat_unavailable")?;
        let begin = connection
            .query("BEGIN", &[])
            .map_err(|_| "heartbeat_unavailable")?;
        if begin.command != "BEGIN" || begin.transaction != Transaction::InTransaction {
            return Err("heartbeat_unavailable");
        }
        let now = now.isoformat();
        let changed = connection.query("UPDATE workers SET last_seen=$3::timestamptz WHERE worker_id=$1 AND tenant_id=$2 RETURNING worker_id", &[Some(&worker.id), Some(&worker.tenant), Some(&now)]).map_err(|_| "heartbeat_unavailable")?;
        if changed.transaction != Transaction::InTransaction
            || changed.columns.len() != 1
            || changed.rows.len() > 1
            || !matches!(changed.command.as_str(), "UPDATE 0" | "UPDATE 1")
            || changed
                .rows
                .iter()
                .any(|row| row.as_slice() != [Some(worker.id.clone())])
        {
            return Err("heartbeat_unavailable");
        }
        // Dropping the dedicated session rolls back every pre-commit failure.
        // Never retry a COMMIT whose outcome cannot be confirmed.
        let commit = connection
            .query("COMMIT", &[])
            .map_err(|_| "heartbeat_outcome_unknown")?;
        if commit.command != "COMMIT" || commit.transaction != Transaction::Idle {
            return Err("heartbeat_outcome_unknown");
        }
        Ok(!changed.rows.is_empty())
    })();
    Some(match result {
        Ok(true) => no_store(Response::json(
            200,
            &Value::Object(Object::from([("success".into(), Value::Bool(true))])),
        )),
        Ok(false) => failure(404, "worker_not_registered"),
        Err(detail) => failure(503, detail),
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
