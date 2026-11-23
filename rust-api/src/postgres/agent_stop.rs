//! Stop only a local process owned by this API runtime.
use super::{
    agent_runtime,
    conversations::Database,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    conversations::access,
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workspaces/")?
            .strip_suffix("/stop")?,
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    runtime: Option<&agent_runtime::Runtime>,
) -> Response {
    let (tenant, _) = match super::queue_runs::authorize(identity, &services, "codebases:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let Some(id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_stop_request");
    }
    let database = match Database::from_config(services.database) {
        Ok(d) => d,
        Err(_) => return failure(503, "workspace_unavailable"),
    };
    let workspace =
        match access::authorize_workspace(&id, identity, &database, services.opa, services.roles) {
            Ok(w) if w.tenant_id() == tenant && w.may_write() => w,
            _ => return failure(403, "workspace_forbidden"),
        };
    let Some(runtime) = runtime else {
        return failure(503, "local_agent_runtime_unavailable");
    };
    match runtime.stop(&workspace) {
        Ok(stopped) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(stopped == Some(true))),
                ("process_stopped".into(), Value::Bool(stopped.is_some())),
            ])),
        )),
        Err(_) => failure(503, "local_agent_stop_unconfirmed"),
    }
}
