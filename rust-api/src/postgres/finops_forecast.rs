//! Monthly cost projection from a single tenant-bound statement snapshot.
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
pub const PATH: &str = "/v1/finops/forecast";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "billing:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if request.target.contains('?') || !request.body.is_empty() {
        return failure(422, "invalid_forecast_request");
    }
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        for (sql, tag) in [
            ("BEGIN READ ONLY", "BEGIN"),
            ("SET LOCAL statement_timeout='15s'", "SET"),
        ] {
            let result = conn.query(sql, &[]).map_err(|_| Error::Unavailable)?;
            if result.command != tag || result.transaction != Transaction::InTransaction {
                return Err(Error::Unavailable);
            }
        }
        let result = one(
            &mut conn,
            include_str!("../../sql/finops_forecast.sql"),
            &[Some(&tenant), Some(&now.isoformat())],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(result)
    })();
    match result {
        Ok(v) => no_store(Response::json(200, &Value::Object(v))),
        Err(_) => failure(503, "forecast_unavailable"),
    }
}
