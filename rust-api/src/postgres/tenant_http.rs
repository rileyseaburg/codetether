//! Current-tenant lookup for authenticated UI startup. Identity is supplied by
//! the credential verifier; URL/body fields never choose tenant scope.
use super::{Transaction, usage::Config};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::AccessError,
};

const SELECT: &str = "SELECT to_jsonb(tenant_view) FROM (
    SELECT id, realm_name, display_name, plan, stripe_customer_id,
           stripe_subscription_id, created_at, updated_at,
           k8s_namespace AS instance_namespace, k8s_external_url AS instance_url,
           instance_provisioning_status AS provisioning_status,
           instance_observed_at AS provisioning_observed_at
    FROM tenants WHERE id = $1 OR realm_name = $2
    ORDER BY CASE WHEN id = $1 THEN 0 ELSE 1 END LIMIT 1
) AS tenant_view";

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    roles: &RoleConfig,
) -> Option<Response> {
    if request.path() != "/v1/tenants/me" {
        return None;
    }
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => {
            return Some(match error {
                AccessError::Unauthenticated => failure(401, "unauthenticated"),
                AccessError::Forbidden => failure(403, "forbidden"),
                AccessError::Unavailable => failure(503, "identity_unavailable"),
            });
        }
    };
    if build_input(&user, "tenants:read", &Object::new(), roles).is_err() {
        return Some(failure(401, "invalid_identity"));
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return Some(response);
    }
    let (Ok(tenant), Ok(realm)) = (scope(&user, "tenant_id"), scope(&user, "realm_name")) else {
        return Some(failure(401, "invalid_identity"));
    };
    if tenant.is_none() && realm.is_none() {
        return Some(failure(
            404,
            "No tenant associated with this user. Please complete signup.",
        ));
    }
    let result = (|| {
        let mut connection = config.connect()
        .map_err(|_| ())?;
        let result = connection.query(SELECT, &[tenant, realm]).map_err(|_| ())?;
        if result.transaction != Transaction::Idle
            || result.columns.len() != 1
            || !result.command.starts_with("SELECT ")
            || result.rows.len() > 1
        {
            return Err(());
        }
        let Some(row) = result.rows.into_iter().next() else {
            return Ok(None);
        };
        let [Some(value)] = row.as_slice() else {
            return Err(());
        };
        let Value::Object(row) = json::parse(value).map_err(|_| ())? else {
            return Err(());
        };
        for key in ["id", "realm_name", "plan"] {
            if !matches!(row.get(key), Some(Value::String(value)) if !value.is_empty()) {
                return Err(());
            }
        }
        for key in [
            "display_name",
            "stripe_customer_id",
            "stripe_subscription_id",
            "created_at",
            "updated_at",
            "instance_namespace",
            "instance_url",
            "provisioning_status",
            "provisioning_observed_at",
        ] {
            if !matches!(row.get(key), Some(Value::String(_) | Value::Null)) {
                return Err(());
            }
        }
        if row.len() != 12 {
            return Err(());
        }
        Ok(Some(row))
    })();
    Some(match result {
        Ok(Some(row)) => no_store(Response::json(200, &Value::Object(row))),
        Ok(None) => failure(
            404,
            "No tenant associated with this user. Please complete signup.",
        ),
        Err(()) => failure(503, "tenant_lookup_unavailable"),
    })
}
fn scope<'a>(user: &'a Object, key: &str) -> Result<Option<&'a str>, ()> {
    match user.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() => Ok(None),
        Some(Value::String(value))
            if value.len() <= 512 && !value.chars().any(char::is_control) =>
        {
            Ok(Some(value))
        }
        _ => Err(()),
    }
}
fn failure(status: u16, detail: &str) -> Response {
    no_store(Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    ))
}
fn no_store(mut response: Response) -> Response {
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}
