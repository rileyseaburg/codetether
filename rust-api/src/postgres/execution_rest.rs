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
    Task { id: String, cancel: bool },
}
pub fn route(path: &str) -> Option<Route> {
    if path == "/v1/agent/tasks" {
        return Some(Route::List);
    }
    let tail = path.strip_prefix("/v1/agent/tasks/")?;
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
    let permission = if cancel { "tasks:write" } else { "tasks:read" };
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
    let method = if cancel { "POST" } else { "GET" };
    if request.method != method {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), method.into()));
        return Some(response);
    }
    let config = services.database;
    let database = match Database::connect(
        &config.socket,
        &config.user,
        &config.database,
        config.timeout,
    ) {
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
    let Route::Task { id, .. } = route else {
        return Some(super::execution_listing::handle(request, &store, &access));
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
        Ok(Some(task)) if !cancel => no_store(Response::json(200, &task.to_value())),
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
