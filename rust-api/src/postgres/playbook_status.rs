//! Global orchestration status from durable records, not process-local counters.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    playbook_execution,
};
use crate::{
    http::{Request, Response},
    json::{self, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/proactive/orchestrator/status";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    if let Err(error) = playbook_execution::authorize(&services, identity) {
        return failure(
            if error == Error::Forbidden { 403 } else { 503 },
            "orchestrator_access_denied",
        );
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_status_request");
    }
    let enabled = match std::env::var("MARKETING_ORCHESTRATOR_ENABLED").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("true") => true,
        Ok("false") => false,
        _ => return failure(503, "invalid_orchestrator_configuration"),
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let row = one(
            &mut conn,
            include_str!("../../sql/playbook_status.sql"),
            &[Some(&now.isoformat())],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut conn, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(row)
    })();
    match result {
        Ok(mut row) => {
            if row.remove("too_large") == Some(Value::Bool(true)) {
                return failure(413, "orchestrator_result_too_large");
            }
            row.insert("running".into(), Value::Bool(false));
            row.insert("enabled".into(), Value::Bool(enabled));
            row.insert("execution_mode".into(), Value::String("request".into()));
            row.insert("status_available".into(), Value::Bool(true));
            let body = Value::Object(row);
            if json::encode(&body).len() > 1024 * 1024 {
                return failure(413, "orchestrator_result_too_large");
            }
            no_store(Response::json(200, &body))
        }
        Err(_) => failure(503, "orchestrator_status_unavailable"),
    }
}
