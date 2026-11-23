//! Authenticated user's subscription and usage snapshot; no Stripe call needed.
use super::{
    Transaction, billing_portal,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/users/billing/status";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let owner = match billing_portal::subject_for(&services, identity, "billing:read") {
        Ok(owner) => owner,
        Err(Error::Unavailable) => return failure(503, "billing_unavailable"),
        Err(_) => return failure(403, "billing_forbidden"),
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if request.target != PATH || !request.body.is_empty() {
        return failure(422, "invalid_billing_status_request");
    }
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        c.query("SET LOCAL TIME ZONE 'UTC'", &[])
            .map_err(|_| Error::Unavailable)?;
        let Some(mut row) = one(
            &mut c,
            include_str!("../../sql/user_billing_status.sql"),
            &[Some(&owner.0), Some(&owner.1)],
        )?
        else {
            return Ok(None);
        };
        if let Some(value) = row.get("current_period_end").filter(|v| **v != Value::Null) {
            let timestamp = Timestamp::from_value(value).map_err(|_| Error::Unavailable)?;
            row.insert(
                "current_period_end".into(),
                Value::String(timestamp.isoformat()),
            );
        }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(Some(row))
    })();
    match result {
        Ok(Some(row)) => no_store(Response::json(200, &Value::Object(row))),
        Ok(None) => failure(404, "user_not_found"),
        Err(_) => failure(503, "billing_unavailable"),
    }
}
