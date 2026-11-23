//! User-controlled Git token rotation. Management never returns token material.
use super::{
    Transaction,
    execution_claim::{command, one},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    git_credentials::{Binding, Error, Token},
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, input::build_input},
    protocol::rpc::tasks::AccessError,
    vault::{self, Store},
};
fn owner(
    workspace: &str,
    services: &Services<'_>,
    authenticate: &mut impl FnMut() -> Result<Object, AccessError>,
) -> Result<(String, String, String), Response> {
    let user = authenticate().map_err(access_failure)?;
    if !matches!(user.get("auth_source"),Some(Value::String(s)) if matches!(s.as_str(),"keycloak"|"self-service"))
    {
        return Err(failure(403, "user_identity_required"));
    }
    let text = |key| match user.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => Err(failure(403, "user_identity_required")),
    };
    let tenant = text("tenant_id")?;
    let uid = text("user_id")?;
    let resource = Object::from([
        ("tenant_id".into(), Value::String(tenant.clone())),
        ("workspace_id".into(), Value::String(workspace.into())),
    ]);
    let input = build_input(&user, "codebases:write", &resource, services.roles)
        .map_err(|_| failure(403, "forbidden"))?;
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Err(failure(403, "forbidden")),
        Err(_) => return Err(failure(503, "policy_unavailable")),
    }
    let record=(||{
        let mut c=services.database.connect().map_err(|_|())?;
        command(&mut c,"BEGIN",Transaction::InTransaction).map_err(|_|())?;
        c.batch("SET LOCAL statement_timeout='5s'").map_err(|_|())?;
        let row=one(&mut c,"SELECT jsonb_build_object('git_url',git_url) FROM workspaces WHERE id=$1 AND tenant_id=$2",&[Some(workspace),Some(&tenant)]).map_err(|_|())?;
        command(&mut c,"ROLLBACK",Transaction::Idle).map_err(|_|())?;
        Ok::<_,()>(row)
    })().map_err(|_|failure(503,"workspace_unavailable"))?.ok_or_else(||failure(404,"workspace_not_found"))?;
    let Some(Value::String(url)) = record.get("git_url") else {
        return Err(failure(409, "git_remote_not_configured"));
    };
    Ok((tenant, uid, url.clone()))
}
pub fn handle(
    request: &Request,
    services: Services<'_>,
    store: Option<&Store>,
    mut authenticate: impl FnMut() -> Result<Object, AccessError>,
) -> Response {
    let Some(workspace) = super::git_credential_http::route(request.path()) else {
        return failure(404, "not_found");
    };
    let initial = match owner(&workspace, &services, &mut authenticate) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !matches!(request.method.as_str(), "GET" | "PUT" | "DELETE") {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET, PUT, DELETE".into()));
        return r;
    }
    if request.target.contains('?') || request.body.len() > 32768 {
        return failure(422, "invalid_credential_management_request");
    }
    let binding = match Binding::new(&initial.0, &workspace, &initial.2) {
        Ok(v) => v,
        Err(_) => return failure(409, "invalid_git_remote"),
    };
    let mut authorized = || {
        owner(&workspace, &services, &mut authenticate)
            .ok()
            .as_ref()
            == Some(&initial)
    };
    let Some(store) = store else {
        return failure(503, "git_vault_unavailable");
    };
    if request.method == "GET" {
        if !request.body.is_empty() {
            return failure(422, "unexpected_body");
        }
        return match store.current(binding.key(), &mut authorized) {
            Ok(version) => no_store(Response::json(
                200,
                &Value::Object(Object::from([(
                    "current_version".into(),
                    Value::from(version.map_or(0, |v| v.number())),
                )])),
            )),
            Err(e) => storage_error(e),
        };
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
    let Some(Value::Object(body)) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    else {
        return failure(422, "invalid_credential_management_request");
    };
    let number = |key| match body.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
        _ => None,
    };
    if request.method == "DELETE" {
        let Some(version) = number("version").filter(|v| *v > 0) else {
            return failure(422, "version_required");
        };
        if body.len() != 1 {
            return failure(422, "invalid_credential_management_request");
        };
        let result = store
            .version(binding.key(), version)
            .and_then(|v| store.delete(&v, &mut authorized));
        return match result {
            Ok(()) if authorized() => no_store(Response::json(
                200,
                &Value::Object(Object::from([(
                    "deleted_version".into(),
                    Value::from(version),
                )])),
            )),
            Ok(()) => failure(503, "credential_mutation_outcome_requires_reconciliation"),
            Err(e) => storage_error(e),
        };
    }
    if body
        .keys()
        .any(|k| !["token", "token_type", "expires_at", "expected_version"].contains(&k.as_str()))
    {
        return failure(422, "invalid_credential_management_request");
    };
    let Some(expected) = number("expected_version") else {
        return failure(422, "expected_version_required");
    };
    let Some(Value::String(value)) = body.get("token") else {
        return failure(422, "token_required");
    };
    let kind = match body.get("token_type") {
        None => "pat",
        Some(Value::String(s)) => s,
        _ => return failure(422, "invalid_token_type"),
    };
    let expires_at = match body.get("expires_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return failure(422, "invalid_expiry"),
    };
    match binding.write(
        store,
        Token {
            value,
            kind,
            expires_at,
        },
        expected,
        &mut authorized,
    ) {
        Ok(version) if authorized() => no_store(Response::json(
            200,
            &Value::Object(Object::from([(
                "version".into(),
                Value::from(version.number()),
            )])),
        )),
        Ok(_) => failure(503, "credential_mutation_outcome_requires_reconciliation"),
        Err(Error::Invalid) => failure(422, "invalid_git_token"),
        Err(Error::Vault(e)) => storage_error(e),
        Err(_) => failure(503, "git_credentials_unavailable"),
    }
}
fn storage_error(error: vault::Error) -> Response {
    match error {
        vault::Error::Forbidden => failure(403, "forbidden"),
        vault::Error::Rejected(400) => failure(409, "credential_version_conflict"),
        vault::Error::Invalid => failure(422, "invalid_credential_version"),
        _ => failure(503, "credential_storage_outcome_requires_reconciliation"),
    }
}
