//! Global queue operations visibility, guarded by the central administrator policy.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const PATH: &str = "/v1/queue/status";
pub const SQL: &str = include_str!("../../sql/admin_queue_summary.sql");

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    // Global is explicit; neither a missing tenant lookup nor a request field
    // can broaden a user-scoped query into a global one.
    let resource = Object::from([
        ("type".into(), Value::String("queue_status".into())),
        ("tenant_id".into(), Value::Null),
    ]);
    let input = match build_input(&user, "admin:access", &resource, services.roles) {
        Ok(input) => input,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_queue_status_request");
    }
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let value = one(&mut connection, SQL, &[])?.ok_or(Error::Unavailable)?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(Value::Object(value))
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "queue_unavailable"),
    }
}
