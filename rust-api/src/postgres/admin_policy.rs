//! Authorized access to the configured policy file; sidecar reload is explicit.
use super::{
    admin_directory::authorize,
    execution_claim::Error,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{self, Rule, access::IdentityVerifier, input::build_input},
};
use std::path::Path;
pub const CATALOG: &str = "/v1/admin/policy/rbac";
pub const ROLES: &str = "/v1/admin/policy/roles/";
pub fn matches(path: &str) -> bool {
    path == CATALOG
        || path
            .strip_prefix(ROLES)
            .is_some_and(|s| !s.is_empty() && !s.contains('/'))
}
fn allowed(identity: &impl IdentityVerifier, services: &Services<'_>) -> Result<(), Error> {
    authorize(identity, services)?;
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(
        &user,
        "admin:manage_policies",
        &Object::from([("tenant_id".into(), Value::Null)]),
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    if services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    path: &Path,
) -> Response {
    if let Err(e) = allowed(identity, &services) {
        return failure(
            if e == Error::Forbidden { 403 } else { 503 },
            "policy_access_denied",
        );
    }
    let read = request.path() == CATALOG;
    let method = if read { "GET" } else { "PUT" };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return r;
    }
    if request.target.contains('?') || (read && !request.body.is_empty()) {
        return failure(422, "invalid_policy_request");
    }
    let result = if read {
        policy::editor::catalog(path)
    } else {
        match request.path().strip_prefix(ROLES) {
            Some(name) => policy::editor::update(path, name, &request.body),
            None => return failure(404, "not_found"),
        }
    };
    match result {
        Ok(v) => no_store(Response::json(200, &v)),
        Err(e) => failure(
            match e {
                policy::editor::Error::Invalid => 422,
                policy::editor::Error::Conflict => 409,
                policy::editor::Error::Unavailable => 503,
            },
            "policy_operation_failed",
        ),
    }
}
pub fn from_environment(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    if let Err(e) = allowed(identity, &services) {
        return failure(
            if e == Error::Forbidden { 403 } else { 503 },
            "policy_access_denied",
        );
    }
    match std::env::var("CODETETHER_POLICY_DATA_FILE") {
        Ok(p) => handle(request, identity, services, Path::new(&p)),
        Err(_) => failure(503, "policy_file_not_configured"),
    }
}
