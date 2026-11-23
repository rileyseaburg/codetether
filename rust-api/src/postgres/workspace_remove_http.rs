//! Authorized workspace removal; remote runtime cleanup must already be complete.
use super::{
    agent_runtime,
    conversations::Database,
    execution_claim::Error,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    conversations::access,
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
};

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    local_runtime: Option<&agent_runtime::Runtime>,
) -> Response {
    let caller = match super::queue_runs::authorize(identity, &services, "codebases:delete") {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if request.method != "DELETE" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "DELETE".into()));
        return response;
    }
    let Some(id) = super::workspace_http::detail_id(request.path()) else {
        return failure(404, "not_found");
    };
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_workspace_removal");
    }
    let database = match Database::from_config(services.database) {
        Ok(database) => database,
        Err(_) => return failure(503, "workspace_unavailable"),
    };
    let workspace =
        match access::authorize_workspace(&id, identity, &database, services.opa, services.roles) {
            Ok(workspace) if workspace.tenant_id() == caller.0 && workspace.may_write() => {
                workspace
            }
            _ => return failure(403, "workspace_forbidden"),
        };
    // stop only processes owned by this runtime. A persisted port is never
    // treated as permission to kill an unrelated process.
    if let Some(runtime) = local_runtime {
        match runtime.stop(&workspace) {
            Ok(Some(false)) => return failure(409, "workspace_owner_changed"),
            Err(_) => return failure(503, "local_agent_stop_unconfirmed"),
            _ => (),
        }
    }
    let result = super::workspace_remove::remove(services.database, &workspace, || {
        super::queue_runs::authorize(identity, &services, "codebases:delete")
            .is_ok_and(|current| current == caller)
    });
    match result {
        Ok(()) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("workspace_id".into(), Value::String(id)),
            ])),
        )),
        Err(Error::Conflict) => failure(409, "workspace_requires_quiescence_and_runtime_cleanup"),
        Err(Error::Forbidden) => failure(403, "workspace_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_workspace_removal"),
        Err(Error::Unavailable) => failure(503, "workspace_removal_unavailable"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("workspace_removal_outcome_unknown".into()),
                ),
                ("workspace_id".into(), Value::String(id)),
            ])),
        )),
    }
}
