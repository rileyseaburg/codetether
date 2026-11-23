//! Admin dashboard composition and read-only instance listing.
use super::{
    admin_directory::authorize,
    admin_health, admin_instances, admin_metrics,
    execution_claim::Error,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const DASHBOARD: &str = "/v1/admin/dashboard";
pub const INSTANCES: &str = "/v1/admin/instances";
pub fn from_environment(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return denied(e);
    }
    match admin_health::Config::from_environment() {
        Ok(config) => handle(request, identity, services, now, &config),
        Err(e) => denied(e),
    }
}
fn denied(e: Error) -> Response {
    failure(
        if e == Error::Forbidden { 403 } else { 503 },
        "admin_dashboard_unavailable",
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    config: &admin_health::Config,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return denied(e);
    }
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if !matches!(request.target.as_str(), DASHBOARD | INSTANCES) || !request.body.is_empty() {
        return failure(422, "invalid_dashboard_request");
    }
    let scoped = || Services {
        database: services.database,
        opa: services.opa,
        roles: services.roles,
    };
    let cluster = match admin_instances::snapshot(identity, scoped(), config.kubernetes.as_ref()) {
        Ok(c) => c,
        Err(e) => return denied(e),
    };
    if request.path() == INSTANCES {
        let data = match cluster {
            None => Object::from([
                ("available".into(), Value::Bool(false)),
                (
                    "message".into(),
                    Value::String("Kubernetes not available or not configured".into()),
                ),
                ("instances".into(), Value::Array(vec![])),
            ]),
            Some(c) => Object::from([
                ("available".into(), Value::Bool(true)),
                (
                    "summary".into(),
                    Value::Object(
                        [
                            ("total", "total_namespaces"),
                            ("running", "running_instances"),
                            ("suspended", "suspended_instances"),
                            ("total_pods", "total_pods"),
                            ("healthy_pods", "healthy_pods"),
                        ]
                        .into_iter()
                        .map(|(k, v)| (k.into(), c.get(v).cloned().unwrap_or(Value::Null)))
                        .collect(),
                    ),
                ),
                (
                    "instances".into(),
                    c.get("instances").cloned().unwrap_or(Value::Array(vec![])),
                ),
            ]),
        };
        return no_store(Response::json(200, &Value::Object(data)));
    }
    let mut data = match admin_metrics::snapshot(identity, scoped(), now) {
        Ok(c) => c,
        Err(e) => return denied(e),
    };
    let health = match admin_health::snapshot(identity, scoped(), config) {
        Ok(c) => c,
        Err(e) => return denied(e),
    };
    data.insert(
        "k8s_cluster".into(),
        cluster.map(Value::Object).unwrap_or(Value::Null),
    );
    data.insert("system_health".into(), Value::Object(health));
    no_store(Response::json(200, &Value::Object(data)))
}
