//! Durable worker removal, followed by generation-bound live registry cleanup.
use super::{Session, Transaction, usage::Config};
use crate::{
    conversations::worker_sync::{Error, IdentityVerifier},
    http::{Request, Response},
    json::{Object, Value},
    workers::ConnectedRegistry,
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workers/")?
            .strip_suffix("/unregister")?,
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    registry: &ConnectedRegistry,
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
    if requested != worker.id {
        return Some(failure(403, "worker_mismatch"));
    }
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return Some(response);
    }
    let removal = match registry.prepare_removal(&worker.tenant, &worker.id) {
        Ok(removal) => removal,
        Err(_) => return Some(failure(503, "registry_unavailable")),
    };
    let removed = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| (503, "unregister_unavailable"))?;
        let begun = connection
            .query("BEGIN", &[])
            .map_err(|_| (503, "unregister_unavailable"))?;
        if begun.transaction != Transaction::InTransaction || begun.command != "BEGIN" {
            return Err((503, "unregister_unavailable"));
        }
        let owner = connection
            .query(
                "SELECT worker_id FROM workers WHERE worker_id=$1 AND tenant_id=$2 FOR UPDATE",
                &[Some(&worker.id), Some(&worker.tenant)],
            )
            .map_err(|_| (503, "unregister_unavailable"))?;
        if owner.rows.is_empty() {
            return Err((404, "worker_not_registered"));
        }
        if owner.transaction != Transaction::InTransaction
            || owner.rows != vec![vec![Some(worker.id.clone())]]
        {
            return Err((503, "unregister_unavailable"));
        }
        // Lock all cascading dependants before checking tenancy. The parent
        // lock also prevents new FK references until deletion commits.
        for sql in [
            "SELECT tenant_id FROM agent_definitions WHERE worker_id=$1 FOR UPDATE",
            "SELECT tenant_id FROM workspaces WHERE worker_id=$1 FOR UPDATE",
        ] {
            let children = connection
                .query(sql, &[Some(&worker.id)])
                .map_err(|_| (503, "unregister_unavailable"))?;
            if children.transaction != Transaction::InTransaction || children.columns.len() != 1 {
                return Err((503, "unregister_unavailable"));
            }
            if children
                .rows
                .iter()
                .any(|row| row.as_slice() != [Some(worker.tenant.clone())])
            {
                return Err((409, "dependent_tenant_conflict"));
            }
        }
        let deleted = connection
            .query(
                "DELETE FROM workers WHERE worker_id=$1 AND tenant_id=$2 RETURNING worker_id",
                &[Some(&worker.id), Some(&worker.tenant)],
            )
            .map_err(|_| (503, "unregister_unavailable"))?;
        if deleted.transaction != Transaction::InTransaction
            || deleted.command != "DELETE 1"
            || deleted.rows != vec![vec![Some(worker.id.clone())]]
        {
            return Err((503, "unregister_unavailable"));
        }
        let committed = connection
            .query("COMMIT", &[])
            .map_err(|_| (503, "unregister_outcome_unknown"))?;
        if committed.command != "COMMIT" || committed.transaction != Transaction::Idle {
            return Err((503, "unregister_outcome_unknown"));
        }
        Ok(())
    })();
    Some(match removed {
        Err((status, detail)) => failure(status, detail),
        Ok(()) => {
            let mut response = no_store(Response::json(
                200,
                &Value::Object(Object::from([
                    ("success".into(), Value::Bool(true)),
                    (
                        "message".into(),
                        Value::String("Worker unregistered".into()),
                    ),
                ])),
            ));
            match registry.remove_prepared(removal) {
                Ok(true) => (),
                Ok(false) => response
                    .headers
                    .push(("X-CodeTether-Registry-Cleanup".into(), "superseded".into())),
                Err(_) => response
                    .headers
                    .push(("X-CodeTether-Registry-Cleanup".into(), "failed".into())),
            };
            response
        }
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
