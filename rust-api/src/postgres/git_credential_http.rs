//! Git token delivery to currently assigned, verified workers only.
use super::{
    Transaction,
    execution_claim::{command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    conversations::worker_sync::WorkerIdentity,
    git_credentials::{Binding, Error},
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, input::build_input},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
    vault::{self, Store},
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/workspaces/")?
            .strip_suffix("/git/credentials")?,
    )
}
fn authorize(
    workspace: &str,
    services: &Services<'_>,
    authenticate: &mut impl FnMut() -> Result<(WorkerIdentity, Object), AccessError>,
) -> Result<(String, String, String), Response> {
    let (worker, user) = authenticate().map_err(super::execution_rest::access_failure)?;
    if worker.id.is_empty()
        || worker.tenant.is_empty()
        || user.get("tenant_id") != Some(&Value::String(worker.tenant.clone()))
    {
        return Err(failure(403, "worker_identity_required"));
    }
    let resource = Object::from([
        ("tenant_id".into(), Value::String(worker.tenant.clone())),
        ("workspace_id".into(), Value::String(workspace.into())),
    ]);
    let input = build_input(&user, "codebases:write", &resource, services.roles)
        .map_err(|_| failure(403, "forbidden"))?;
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Err(failure(403, "forbidden")),
        Err(_) => return Err(failure(503, "policy_unavailable")),
    }
    let row=(||{
        let mut c=services.database.connect().map_err(|_|())?;
        command(&mut c,"BEGIN",Transaction::InTransaction).map_err(|_|())?;
        c.batch("SET LOCAL statement_timeout='5s'").map_err(|_|())?;
        let row=one(&mut c,"SELECT jsonb_build_object('git_url',w.git_url) FROM workspaces w JOIN workers worker ON worker.worker_id=w.worker_id AND worker.tenant_id=w.tenant_id WHERE w.id=$1 AND w.tenant_id=$2 AND w.worker_id=$3 AND worker.status='active' AND w.status IS DISTINCT FROM 'pending_registration'",&[Some(workspace),Some(&worker.tenant),Some(&worker.id)]).map_err(|_|())?;
        command(&mut c,"ROLLBACK",Transaction::Idle).map_err(|_|())?;
        Ok::<_,()>(row)
    })().map_err(|_|failure(503,"workspace_unavailable"))?.ok_or_else(||failure(403,"workspace_not_assigned"))?;
    let Some(Value::String(url)) = row.get("git_url") else {
        return Err(failure(404, "git_remote_not_configured"));
    };
    Ok((worker.tenant, worker.id, url.clone()))
}
pub fn handle(
    request: &Request,
    services: Services<'_>,
    store: Option<&Store>,
    now: &Timestamp,
    authenticate: impl FnMut() -> Result<(WorkerIdentity, Object), AccessError>,
) -> Response {
    handle_with_github(request, services, store, now, None, authenticate)
}
pub fn handle_with_github(
    request: &Request,
    services: Services<'_>,
    store: Option<&Store>,
    now: &Timestamp,
    github: Option<&crate::github::workspace_credentials::Config>,
    mut authenticate: impl FnMut() -> Result<(WorkerIdentity, Object), AccessError>,
) -> Response {
    let Some(workspace) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let owner = match authorize(&workspace, &services, &mut authenticate) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target.contains('?') || request.body.len() > 8192 {
        return failure(422, "invalid_credential_request");
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return failure(415, "unsupported_media_type");
    }
    let asserted: Vec<_> = request.header_values("x-worker-id").collect();
    if asserted.len() > 1 || asserted.first().is_some_and(|id| *id != owner.1.as_bytes()) {
        return failure(403, "worker_mismatch");
    }
    let Some(Value::Object(body)) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    else {
        return failure(422, "invalid_credential_request");
    };
    let binding = match Binding::new(&owner.0, &workspace, &owner.2) {
        Ok(v) => v,
        Err(_) => return failure(409, "invalid_git_remote"),
    };
    if crate::git_remote::Remote::parse(&owner.2).map_or(true, |remote| {
        remote.matches_credential_request(&body).is_err()
    }) {
        return failure(403, "git_remote_mismatch");
    }
    if let Some(github) = github.filter(|g| g.bound(&owner.0, &workspace)) {
        return match github.mint(
            &owner.0,
            &workspace,
            &owner.2,
            &body,
            || {
                authorize(&workspace, &services, &mut authenticate)
                    .ok()
                    .as_ref()
                    == Some(&owner)
            },
            || {
                Timestamp::now_naive_utc()
                    .map_err(|_| crate::github::installation_token::Error::Unavailable)
            },
        ) {
            Ok(material) => no_store(Response::json(200, &material)),
            Err(crate::github::installation_token::Error::Forbidden) => {
                failure(403, "github_credential_forbidden")
            }
            Err(_) => failure(503, "github_credential_unavailable"),
        };
    }
    let Some(store) = store else {
        return failure(503, "git_vault_unavailable");
    };
    match binding.read(store, &body, now, || {
        authorize(&workspace, &services, &mut authenticate)
            .ok()
            .as_ref()
            == Some(&owner)
    }) {
        Ok(Some(material)) => no_store(Response::json(200, &material.into_value())),
        Ok(None) => failure(404, "git_credentials_not_found"),
        Err(Error::Forbidden | Error::Vault(vault::Error::Forbidden)) => failure(403, "forbidden"),
        Err(Error::Expired) => failure(409, "git_credentials_expired"),
        Err(_) => failure(503, "git_credentials_unavailable"),
    }
}
