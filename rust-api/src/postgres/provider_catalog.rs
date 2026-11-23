//! Supported provider configuration forms; never a global credential inventory.
use super::{
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs,
};
use crate::{
    http::{Request, Response},
    json,
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/agent/providers";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let initial = match queue_runs::authorize(identity, &services, "agent:read") {
        Ok(value) => value,
        Err(response) => return response,
    };
    if request.path() != PATH {
        return failure(404, "not_found");
    }
    if request.method != "GET" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH || !request.body.is_empty() {
        return failure(422, "invalid_provider_catalog_request");
    }
    let catalog =
        json::parse(include_str!("provider_catalog.json")).expect("embedded provider catalog");
    match queue_runs::authorize(identity, &services, "agent:read") {
        Ok(current) if current == initial => no_store(Response::json(200, &catalog)),
        Ok(_) => failure(403, "provider_catalog_forbidden"),
        Err(response) => response,
    }
}
