//! Serialized policy evaluation with atomic, hourly-deduplicated breach alerts.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/finops/policies/evaluate";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "billing:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target.contains('?') || !request.body.is_empty() {
        return failure(422, "invalid_policy_evaluation");
    }
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let result = conn
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "SET" || result.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        // A separate statement acquires the per-tenant lock before the evaluation
        // snapshot, so concurrent evaluations see committed deduplication records.
        one(
            &mut conn,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
            &[Some(&tenant)],
        )?
        .ok_or(Error::Unavailable)?;
        let result = one(
            &mut conn,
            include_str!("../../sql/finops_evaluate.sql"),
            &[Some(&tenant), Some(&now.isoformat())],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(result)
    })();
    match result {
        Ok(v) => no_store(Response::json(200, &Value::Object(v))),
        Err(_) => failure(503, "policy_evaluation_unavailable"),
    }
}
