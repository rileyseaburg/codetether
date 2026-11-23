//! Keycloak and configured OPA role catalogs with realm-scoped metadata.
use super::{
    Transaction,
    admin_directory::authorize,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{Object, Value},
    keycloak_admin,
    policy::{self, Rule, access::IdentityVerifier, input::build_input},
};
use std::path::Path;
pub const SYNC: &str = "/v1/admin/rbac/roles/sync";
pub const ROLES: &str = "/v1/admin/rbac/roles";
pub(super) fn allowed(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
) -> Result<Object, Error> {
    authorize(identity, services)?;
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(
        &user,
        "admin:manage_users",
        &Object::from([("tenant_id".into(), Value::Null)]),
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    if services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        Ok(user)
    } else {
        Err(Error::Forbidden)
    }
}
fn realm(request: &Request, user: &Object, fallback: &str) -> Result<String, Error> {
    let explicit = if let Some((_, q)) = request.target.split_once('?') {
        let value = q
            .strip_prefix("realm_name=")
            .filter(|v| !v.contains('&'))
            .ok_or(Error::Invalid)?;
        crate::conversations::session_listing_http::decode(value).ok_or(Error::Invalid)?
    } else {
        String::new()
    };
    let selected = if !explicit.trim().is_empty() {
        explicit.trim()
    } else {
        match user.get("realm_name") {
            Some(Value::String(s)) if !s.is_empty() => s,
            _ => fallback,
        }
    };
    if !keycloak_admin::valid_realm(selected) {
        return Err(Error::Invalid);
    }
    Ok(selected.into())
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: &LocalClient,
    fallback: &str,
    policy_path: &Path,
) -> Response {
    if super::admin_role_assignment::matches(request.path()) {
        return super::admin_role_assignment::handle(request, identity, services, client, fallback, policy_path);
    }
    if request.path() == super::admin_rbac_users::USERS {
        return super::admin_rbac_users::handle(request, identity, services, client, fallback, policy_path);
    }
    let user = match allowed(identity, &services) {
        Ok(u) => u,
        Err(e) => return failed(e),
    };
    let method = if request.path() == SYNC {
        "POST"
    } else {
        "GET"
    };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return r;
    }
    if !matches!(request.path(), ROLES | SYNC) || !request.body.is_empty() {
        return failed(Error::Invalid);
    }
    let realm = match realm(request, &user, fallback) {
        Ok(r) => r,
        Err(e) => return failed(e),
    };
    let Value::Object(catalog) = (match policy::editor::catalog(policy_path) {
        Ok(c) => c,
        Err(_) => return failed(Error::Unavailable),
    }) else {
        return failed(Error::Unavailable);
    };
    let Some(Value::Object(roles)) = catalog.get("roles") else {
        return failed(Error::Unavailable);
    };
    if request.path() == SYNC {
        let desired = roles.keys().cloned().collect();
        return match keycloak_admin::ensure_roles(client, &realm, &desired, || {
            allowed(identity, &services).map(|_| ()).map_err(|e| {
                if e == Error::Forbidden {
                    keycloak_admin::Error::Forbidden
                } else {
                    keycloak_admin::Error::Unavailable
                }
            })
        }) {
            Ok(value) => no_store(Response::json(200, &value)),
            Err(keycloak_admin::Error::Forbidden) => failed(Error::Forbidden),
            Err(_) => failure(502, "keycloak_role_sync_unavailable"),
        };
    }
    let metadata = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let data=one(&mut c,"SELECT jsonb_build_object('tenant_id',(SELECT id FROM tenants WHERE realm_name=$1),'postgres_rls_enabled',COALESCE((SELECT relrowsecurity FROM pg_class WHERE oid=to_regclass('rbac_user_roles')),false))",&[Some(&realm)])?.ok_or(Error::Unavailable)?;
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(data)
    })();
    let mut metadata = match metadata {
        Ok(m) => m,
        Err(e) => return failed(e),
    };
    let keycloak = match keycloak_admin::roles(client, &realm, || {
        allowed(identity, &services).map(|_| ()).map_err(|e| {
            if e == Error::Forbidden {
                keycloak_admin::Error::Forbidden
            } else {
                keycloak_admin::Error::Unavailable
            }
        })
    }) {
        Ok(r) => r,
        Err(keycloak_admin::Error::Forbidden) => return failed(Error::Forbidden),
        Err(_) => return failure(502, "keycloak_role_catalog_unavailable"),
    };
    let opa: Vec<_> = roles.keys().cloned().collect();
    let missing = opa
        .iter()
        .filter(|n| !keycloak.contains(*n))
        .cloned()
        .map(Value::String)
        .collect();
    let synced = matches!(metadata.get("tenant_id"), Some(Value::String(_)));
    metadata.insert("postgres_sync_enabled".into(), Value::Bool(synced));
    metadata.insert(
        "postgres_table".into(),
        Value::String("rbac_user_roles".into()),
    );
    metadata.insert("opa_local_mode".into(), Value::Bool(false));
    metadata.insert(
        "opa_role_source".into(),
        Value::String(policy_path.to_string_lossy().into_owned()),
    );
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("realm_name".into(), Value::String(realm)),
            (
                "opa_roles".into(),
                Value::Array(opa.into_iter().map(Value::String).collect()),
            ),
            (
                "keycloak_roles".into(),
                Value::Array(keycloak.into_iter().map(Value::String).collect()),
            ),
            ("missing_in_keycloak".into(), Value::Array(missing)),
            ("metadata".into(), Value::Object(metadata)),
        ])),
    ))
}
fn failed(error: Error) -> Response {
    failure(
        match error {
            Error::Forbidden => 403,
            Error::Invalid => 422,
            _ => 503,
        },
        "rbac_catalog_unavailable",
    )
}
pub fn from_environment(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    if let Err(e) = allowed(identity, &services) {
        return failed(e);
    }
    let config = match super::admin_health::Config::from_environment() {
        Ok(c) => c,
        Err(e) => return failed(e),
    };
    let Some((client, realm)) = config.keycloak else {
        return failed(Error::Unavailable);
    };
    let path = match std::env::var("CODETETHER_POLICY_DATA_FILE") {
        Ok(p) => p,
        Err(_) => return failed(Error::Unavailable),
    };
    handle(
        request,
        identity,
        services,
        &client,
        &realm,
        Path::new(&path),
    )
}
