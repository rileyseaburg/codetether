//! Authenticated tenant resource usage for the billing dashboard.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{access::IdentityVerifier, input::build_input},
};
pub const PATH: &str = "/v1/billing/usage";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    // This legacy self-service route requires a verified user, not a billing
    // administrator role. Scope comes exclusively from the verified identity.
    if build_input(&user, "billing:read", &Object::new(), services.roles).is_err() {
        return failure(401, "invalid_identity");
    }
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v, Value::String(s) if !s.is_empty()))
    else {
        return failure(400, "tenant_required");
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_usage_request");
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
        let timezone = conn
            .query("SET LOCAL TIME ZONE 'UTC'", &[])
            .map_err(|_| Error::Unavailable)?;
        if timezone.command != "SET" || timezone.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let row = one(
            &mut conn,
            include_str!("../../sql/billing_usage.sql"),
            &[Some(tenant)],
        )?;
        let value = row.map(Value::Object);
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(Some(value)) => no_store(Response::json(200, &value)),
        Ok(None) => failure(404, "tenant_not_found"),
        Err(_) => failure(503, "usage_unavailable"),
    }
}
