//! Tenant-bound session worker observations through the configured Kubernetes gateway.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{Object, Value},
    knative_worker::{self, Scope, State},
    policy::access::IdentityVerifier,
};

pub struct Gateway {
    pub client: LocalClient,
    pub namespace: String,
}
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/sessions/")?
            .strip_suffix("/worker-status")?,
    )
}
pub fn from_environment(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let gateway = match std::env::var("KNATIVE_ENABLED")
        .as_deref()
        .unwrap_or("false")
    {
        "false" => Ok(None),
        "true" => super::agent_trigger_config::client(
            "CODETETHER_KNATIVE_KUBE_GATEWAY_ADDR",
            "CODETETHER_KNATIVE_KUBE_GATEWAY_TOKEN",
        )
        .map(|client| {
            Some(Gateway {
                client,
                namespace: std::env::var("KUBERNETES_NAMESPACE")
                    .unwrap_or_else(|_| "a2a-server".into()),
            })
        }),
        _ => Err(Error::Invalid),
    };
    handle(
        request,
        identity,
        services,
        gateway.as_ref().map(|g| g.as_ref()).map_err(|_| ()),
    )
}
fn record(services: &Services<'_>, session: &str, tenant: &str) -> Result<Option<Object>, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row = one(
        &mut c,
        "SELECT jsonb_build_object('workspace_id',w.id,'tenant_id',w.tenant_id,'created_at',s.created_at,'last_activity',s.last_activity_at) FROM sessions s JOIN workspaces w ON w.id=s.workspace_id WHERE s.id=$1 AND w.tenant_id=$2 AND (s.tenant_id=$2 OR s.tenant_id IS NULL) AND w.status IS DISTINCT FROM 'pending_registration'",
        &[Some(session), Some(tenant)],
    )?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(row)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    gateway: Result<Option<&Gateway>, ()>,
) -> Response {
    let owner = match super::queue_runs::authorize(identity, &services, "sessions:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(session) = route(request.path()) else {
        return failure(404, "not_found");
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_worker_status_request");
    }
    let mut row = match record(&services, &session, &owner.0) {
        Ok(Some(v)) => v,
        Ok(None) => return failure(404, "session_not_found"),
        Err(_) => return failure(503, "worker_status_unavailable"),
    };
    let Some(Value::String(workspace)) = row.get("workspace_id") else {
        return failure(503, "worker_status_unavailable");
    };
    let workspace = workspace.clone();
    let authorized = || {
        super::queue_runs::authorize(identity, &services, "sessions:read")
            .ok()
            .as_ref()
            == Some(&owner)
            && record(&services, &session, &owner.0)
                .ok()
                .flatten()
                .is_some_and(|r| r.get("workspace_id") == Some(&Value::String(workspace.clone())))
    };
    let mut url = Value::Null;
    let status = match gateway {
        Err(()) => return failure(503, "knative_gateway_unavailable"),
        Ok(None) => "disabled",
        Ok(Some(gateway)) => match knative_worker::lookup(
            &gateway.client,
            &Scope {
                namespace: &gateway.namespace,
                session: &session,
                tenant: &owner.0,
                workspace: &workspace,
            },
            authorized,
        ) {
            Ok(None) => "not_found",
            Ok(Some(observation)) => {
                url = observation.url.map_or(Value::Null, Value::String);
                match observation.state {
                    State::Creating => "creating",
                    State::Pending => "pending",
                    State::Ready => "ready",
                    State::Failed => "failed",
                }
            }
            Err(knative_worker::Error::Forbidden) => {
                return failure(403, "worker_status_forbidden");
            }
            Err(_) => return failure(503, "worker_status_unavailable"),
        },
    };
    if !authorized() {
        return failure(403, "worker_status_forbidden");
    }
    row.insert("status".into(), Value::String(status.into()));
    row.insert("url".into(), url);
    row.insert(
        "error_message".into(),
        if status == "disabled" {
            Value::String("Knative spawning is not enabled".into())
        } else {
            Value::Null
        },
    );
    no_store(Response::json(200, &Value::Object(row)))
}
