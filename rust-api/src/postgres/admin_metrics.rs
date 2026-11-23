//! One database snapshot for administration metrics and alerts.
use super::{
    Transaction,
    admin_directory::authorize,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const ALERTS: &str = "/v1/admin/alerts";

/// Live global-admin permission is checked before reading any cross-tenant data.
pub fn snapshot(
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Result<Object, Error> {
    authorize(identity, &services)?;
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    if c.batch(
        "SET TRANSACTION READ ONLY; SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'",
    )
    .map_err(|_| Error::Unavailable)?
        != Transaction::InTransaction
    {
        return Err(Error::Unavailable);
    }
    let data = one(
        &mut c,
        include_str!("../../sql/admin_metrics.sql"),
        &[Some(&now.isoformat())],
    )?
    .ok_or(Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle)?;
    Ok(data)
}
pub fn alerts(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return failure(
            if e == Error::Forbidden { 403 } else { 503 },
            "admin_metrics_denied",
        );
    }
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if request.target != ALERTS || !request.body.is_empty() {
        return failure(422, "invalid_alerts_request");
    }
    match snapshot(identity, services, now) {
        Ok(data) => match data.get("alerts") {
            Some(Value::Array(_)) => no_store(Response::json(200, data.get("alerts").unwrap())),
            _ => failure(503, "admin_metrics_unavailable"),
        },
        Err(e) => failure(
            if e == Error::Forbidden { 403 } else { 503 },
            "admin_metrics_unavailable",
        ),
    }
}
