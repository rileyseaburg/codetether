//! REST access to the same tenant-scoped execution repository used by MCP.
use super::{execution::Database, usage::Config};
use crate::{
    execution::{
        repository::{Error, Repository},
        store::{Publisher, Store},
    },
    http::{Request, Response},
    json::{Object, Value},
    policy::{
        Opa, Rule,
        access::{IdentityVerifier, PolicyAccess},
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::{AccessError, TaskAccess},
    timestamp::Timestamp,
};
pub enum Route {
    List,
    RetiredStatus,
    WorkspaceList(String),
    Task { id: String, cancel: bool },
}
pub fn route(path: &str) -> Option<Route> {
    if let Some(raw) = path
        .strip_prefix("/v1/agent/workspaces/")
        .and_then(|p| p.strip_suffix("/tasks"))
    {
        return Some(Route::WorkspaceList(
            crate::conversations::worker_sync_http::segment(raw)?,
        ));
    }
    if matches!(path, "/v1/agent/tasks" | "/mcp/v1/tasks") {
        return Some(Route::List);
    }
    if let Some(raw) = path.strip_prefix("/mcp/v1/tasks/") {
        return Some(Route::Task {
            id: crate::conversations::worker_sync_http::segment(raw)?,
            cancel: false,
        });
    }
    let tail = path.strip_prefix("/v1/agent/tasks/")?;
    if let Some(raw) = tail.strip_suffix("/status") {
        crate::conversations::worker_sync_http::segment(raw)?;
        return Some(Route::RetiredStatus);
    }
    let (raw, cancel) = tail
        .strip_suffix("/cancel")
        .map_or((tail, false), |id| (id, true));
    Some(Route::Task {
        id: crate::conversations::worker_sync_http::segment(raw)?,
        cancel,
    })
}
pub struct Services<'a, P> {
    pub database: &'a Config,
    pub opa: &'a Opa,
    pub roles: &'a RoleConfig,
    pub publisher: P,
}
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
pub fn handle<P: Publisher>(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_, P>,
    now: &Timestamp,
) -> Option<Response> {
    let route = route(request.path())?;
    let cancel = matches!(route, Route::Task { cancel: true, .. });
    let retired_update = request.method == "PUT"
        && (matches!(route, Route::RetiredStatus) || request.path().starts_with("/mcp/v1/tasks/"));
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return Some(access_failure(error)),
    };
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return Some(failure(403, "tenant_required"));
    };
    if tenant.is_empty() {
        return Some(failure(403, "tenant_required"));
    }
    let permission = if cancel || retired_update || matches!(route, Route::RetiredStatus) {
        "tasks:write"
    } else {
        "tasks:read"
    };
    let input = match build_input(
        &user,
        permission,
        &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return Some(failure(401, "invalid_identity")),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Some(failure(403, "forbidden")),
        Err(_) => return Some(failure(503, "policy_unavailable")),
    }
    if matches!(route, Route::RetiredStatus) && request.method != "PUT" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "PUT".into()));
        return Some(response);
    }
    if retired_update {
        return Some(retired_status_update());
    }
    let method = if cancel { "POST" } else { "GET" };
    if request.method != method {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), method.into()));
        return Some(response);
    }
    let config = services.database;
    if let Route::WorkspaceList(id) = &route {
        match workspace_exists(config, tenant, id) {
            Ok(true) => (),
            Ok(false) => return Some(failure(404, "workspace_not_found")),
            Err(()) => return Some(failure(503, "workspace_unavailable")),
        }
    }
    let database = match Database::from_config(config) {
        Ok(database) => database,
        Err(_) => return Some(failure(503, "execution_unavailable")),
    };
    let store = match Store::new(database, tenant, services.publisher) {
        Ok(store) => store,
        Err(_) => return Some(failure(503, "execution_unavailable")),
    };
    let verified = Verified(user);
    let access = PolicyAccess {
        opa: services.opa,
        identity: &verified,
        resources: &store,
        roles: services.roles,
    };
    let id = match route {
        Route::WorkspaceList(id) => {
            return Some(super::execution_listing::handle_scoped(
                request,
                &store,
                &access,
                Some(&id),
            ));
        }
        Route::List => return Some(super::execution_listing::handle(request, &store, &access)),
        Route::Task { id, .. } => id,
        Route::RetiredStatus => return Some(retired_status_update()),
    };
    if let Err(error) = access.check(permission, &id) {
        return Some(access_failure(error));
    }
    let result = if cancel {
        store.cancel_pending(&id, now)
    } else {
        store.get(&id)
    };
    let mut response = match result {
        Ok(Some(task)) if !cancel => no_store(Response::json(
            200,
            &if request.path().starts_with("/mcp/v1/tasks/") {
                legacy_task(&task, true)
            } else {
                task.to_value()
            },
        )),
        Ok(Some(_)) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("message".into(), Value::String("Task cancelled".into())),
            ])),
        )),
        Ok(None) => failure(404, "task_not_found"),
        Err(Error::NotCancelable) => failure(409, "task_not_cancelable"),
        Err(Error::OutcomeUnknown) => failure(503, "cancellation_outcome_unknown"),
        Err(_) => failure(503, "execution_unavailable"),
    };
    let publication = store.publication_status();
    if publication.failed > 0 {
        response.headers.push((
            "X-CodeTether-Publication-Errors".into(),
            publication.failed.to_string(),
        ));
    }
    Some(response)
}
fn workspace_exists(config: &Config, tenant: &str, id: &str) -> Result<bool, ()> {
    use super::{
        Transaction,
        execution_claim::{command, one},
    };
    let mut c = config.connect().map_err(|_| ())?;
    command(&mut c, "BEGIN", Transaction::InTransaction).map_err(|_| ())?;
    c.batch("SET LOCAL statement_timeout='5s'")
        .map_err(|_| ())?;
    one(
        &mut c,
        "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
        &[Some(tenant)],
    )
    .map_err(|_| ())?;
    let found = one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND status IS DISTINCT FROM 'pending_registration'",&[Some(id),Some(tenant)]).map_err(|_| ())?.is_some();
    command(&mut c, "ROLLBACK", Transaction::Idle).map_err(|_| ())?;
    Ok(found)
}

pub(super) fn access_failure(error: AccessError) -> Response {
    match error {
        AccessError::Unauthenticated => failure(401, "unauthenticated"),
        AccessError::Forbidden => failure(403, "forbidden"),
        AccessError::Unavailable => failure(503, "authorization_unavailable"),
    }
}
pub(super) fn failure(status: u16, detail: &str) -> Response {
    no_store(Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    ))
}
pub(super) fn no_store(mut response: Response) -> Response {
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}

/// Compatibility projection for the old monitor task-read endpoints.
pub(super) fn legacy_task(task: &crate::execution::AgentTask, detail: bool) -> Value {
    let Value::Object(fields) = task.to_value() else {
        unreachable!()
    };
    let mut result = Object::new();
    for (target, source) in [
        ("task_id", "id"),
        ("title", "title"),
        ("description", "prompt"),
        ("status", "status"),
        ("created_at", "created_at"),
    ] {
        result.insert(
            target.into(),
            fields.get(source).cloned().unwrap_or(Value::Null),
        );
    }
    if matches!(result.get("description"), None | Some(Value::Null)) {
        result.insert("description".into(), Value::String(String::new()));
    }
    result.insert(
        "updated_at".into(),
        Value::String(task.updated_at().isoformat()),
    );
    if detail {
        for key in [
            "codebase_id",
            "agent_type",
            "priority",
            "started_at",
            "completed_at",
            "result",
            "error",
        ] {
            result.insert(key.into(), fields.get(key).cloned().unwrap_or(Value::Null));
        }
        if result.get("status") == Some(&Value::String("running".into())) {
            result.insert("status".into(), Value::String("working".into()));
        }
    }
    Value::Object(result)
}

/// The former generic setter wrote the unrelated A2A task table. Do not expose
/// arbitrary state assignment over the durable execution lifecycle.
fn retired_status_update() -> Response {
    let body = crate::json::parse(r#"{
        "detail":"task_status_setter_removed",
        "message":"Use the execution lifecycle operations. Workers claim with workload identity and complete with a current lease; requeue requires an idempotency key.",
        "operations":{
            "claim":"POST /v1/agent/tasks/{task_id}/claim",
            "complete":"POST /v1/agent/tasks/{task_id}/complete",
            "cancel_pending":"POST /v1/agent/tasks/{task_id}/cancel",
            "requeue":"POST /v1/agent/tasks/{task_id}/requeue"
        }
    }"#).expect("static migration response");
    no_store(Response::json(410, &body))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_task_route_decodes_exactly_one_segment() {
        assert!(
            matches!(route("/v1/agent/workspaces/a%20b/tasks"),Some(Route::WorkspaceList(id)) if id=="a b")
        );
        assert!(route("/v1/agent/workspaces/a/b/tasks").is_none());
        assert!(route("/v1/agent/workspaces//tasks").is_none());
    }
    #[test]
    fn legacy_reads_match_exact_routes_and_project_durable_update_time() {
        assert!(matches!(route("/mcp/v1/tasks"), Some(Route::List)));
        assert!(
            matches!(route("/mcp/v1/tasks/a%20b"), Some(Route::Task { id, cancel: false }) if id == "a b")
        );
        assert!(route("/mcp/v1/tasks/id/cancel").is_none());
        assert!(route("/mcp/v1/tasks/").is_none());
        let created = Timestamp::from_value(&Value::String("2026-01-01T00:00:00".into())).unwrap();
        let updated = "2026-01-02T00:00:00";
        let task = crate::execution::AgentTask::from_row(
            &Object::from([
                ("id".into(), Value::String("task".into())),
                ("status".into(), Value::String("running".into())),
                ("updated_at".into(), Value::String(updated.into())),
            ]),
            &created,
        )
        .unwrap();
        let Value::Object(detail) = legacy_task(&task, true) else {
            panic!()
        };
        assert_eq!(detail["task_id"], Value::String("task".into()));
        assert_eq!(detail["status"], Value::String("working".into()));
        assert_eq!(detail["updated_at"], Value::String(updated.into()));
        assert!(detail.contains_key("result"));
        let Value::Object(summary) = legacy_task(&task, false) else {
            panic!()
        };
        assert_eq!(summary["status"], Value::String("running".into()));
        assert!(!summary.contains_key("result"));
    }
}
