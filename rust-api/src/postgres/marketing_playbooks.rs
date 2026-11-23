//! Discovery of built-in marketing playbooks; this endpoint executes no actions.
use super::{
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/proactive/orchestrator/playbooks";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    if let Err(response) = authorize(identity, &services, "proactive:read") {
        return response;
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_playbook_request");
    }
    no_store(Response::json(200, &crate::marketing::catalog()))
}
