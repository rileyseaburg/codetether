//! Tenant-scoped status of the runtime-owned reaper, not other processes.
use super::{
    conversation_runtime::Runtime,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/agent/reaper/health";
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
) -> Response {
    let (tenant, _) = match super::queue_runs::authorize(
        identity,
        &Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        },
        "tasks:read",
    ) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_reaper_status_request");
    }
    match runtime.loops.reaper_health(&tenant) {
        Ok(Some(health)) => no_store(Response::json(200, &Value::Object(health))),
        Ok(None) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("status".into(), Value::String("not_running".into())),
                ("active".into(), Value::Bool(false)),
                ("running".into(), Value::Bool(false)),
            ])),
        )),
        Err(_) => failure(503, "reaper_status_unavailable"),
    }
}
