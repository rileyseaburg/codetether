//! Consistent, tenant-scoped user queue summary from durable PostgreSQL state.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Value},
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/queue/my";
pub const SQL: &str = include_str!("../../sql/user_queue_summary.sql");

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, user) = match authorize(identity, &services, "queue:read") {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_queue_summary_request");
    }
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let value =
            one(&mut connection, SQL, &[Some(&tenant), Some(&user)])?.ok_or(Error::Unavailable)?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(Value::Object(value))
    })();
    match result {
        Ok(value) if json::encode(&value).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &value))
        }
        Ok(_) => failure(413, "queue_summary_too_large"),
        Err(_) => failure(503, "queue_unavailable"),
    }
}
