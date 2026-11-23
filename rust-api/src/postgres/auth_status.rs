//! Public authentication configuration, not a provider-health or login check.
use super::{
    conversation_runtime::Authenticate,
    execution_rest::{failure, no_store},
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
};
pub const PATH: &str = "/v1/auth/status";
pub fn unavailable() -> Object {
    Object::from([
        ("available".into(), Value::Bool(false)),
        (
            "message".into(),
            Value::String("Keycloak authentication not configured".into()),
        ),
        ("keycloak_url".into(), Value::Null),
    ])
}
pub fn handle(request: &Request, authentication: &impl Authenticate) -> Response {
    if request.method != "GET" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH || !request.body.is_empty() {
        return failure(422, "invalid_auth_status_request");
    }
    no_store(Response::json(
        200,
        &Value::Object(authentication.authentication_status()),
    ))
}
/// These were Python-only testing shims, not the web application's Auth.js routes.
pub fn retired(path: &str) -> bool {
    matches!(
        path,
        "/api/auth/csrf"
            | "/api/auth/signin/keycloak"
            | "/api/auth/session"
            | "/api/auth/callback/keycloak"
    )
}
pub fn retired_response() -> Response {
    no_store(Response::json(
        410,
        &Value::Object(Object::from([
            (
                "code".into(),
                Value::String("python_nextauth_shim_retired".into()),
            ),
            (
                "detail".into(),
                Value::String(
                    "Use the web application's Auth.js endpoints or the native OIDC login flow."
                        .into(),
                ),
            ),
            (
                "login_url".into(),
                Value::String(super::auth_oidc::START.into()),
            ),
        ])),
    ))
}
