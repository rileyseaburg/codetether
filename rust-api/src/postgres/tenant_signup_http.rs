//! Signup HTTP adapter. Mount only behind the configured public-signup admission
//! and rate-limit policy; retry keys do not themselves authorize provisioning.
use super::{
    execution_claim::Error,
    signup_intake,
    tenant_provisioning_secrets::Services,
    tenant_signup_stored::{self, Realm},
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    tenant_signup::{Attempt, Input, storage},
    vault::{self, Version},
};
pub const PATH: &str = "/v1/tenants/signup";
#[derive(Clone, Copy)]
pub struct Config<'a> {
    pub realm: Realm<'a>,
    pub dns: Option<super::tenant_signup_stored::Dns<'a>>,
    pub instance: Option<super::tenant_signup_stored::Instance<'a>>,
    pub public_keycloak_origin: &'a str,
}
fn failure(status: u16, detail: &str) -> Response {
    response(
        status,
        Object::from([("detail".into(), Value::String(detail.into()))]),
    )
}
fn response(status: u16, body: Object) -> Response {
    let mut result = Response::json(status, &Value::Object(body));
    result
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    result
}
fn header<'a>(request: &'a Request, key: &'a str) -> Result<&'a str, Error> {
    let mut values = request.header_values(key);
    let value = values.next().ok_or(Error::Invalid)?;
    if values.next().is_some() {
        return Err(Error::Invalid);
    }
    std::str::from_utf8(value).map_err(|_| Error::Invalid)
}
/// Admission/rate limiting must run before this handler. `authorize` is a live
/// policy check, invoked repeatedly, and must bind the configured realm and plan.
/// `authorize_secret` permits only operator-approved exact versions.
pub fn handle(
    request: &Request,
    services: Services<'_>,
    config: Config<'_>,
    mut authorize: impl FnMut(&Attempt) -> bool,
    mut authorize_secret: impl FnMut(&Version) -> bool,
) -> Response {
    if request.target != PATH {
        return failure(404, "not_found");
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.body.len() > 16384 {
        return failure(413, "signup_request_too_large");
    }
    if !header(request, "content-type").is_ok_and(|v| {
        v.split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return failure(415, "application_json_required");
    }
    let key = match header(request, "idempotency-key") {
        Ok(v)
            if (16..=128).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) =>
        {
            v
        }
        _ => return failure(400, "valid_idempotency_key_required"),
    };
    if !crate::identity::tenant_realm::uri(config.public_keycloak_origin, false, true) {
        return failure(503, "signup_configuration_unavailable");
    }
    let input = match Input::parse(&request.body) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_signup_input"),
    };
    let proposed = match input.new_attempt() {
        Ok(v) => v,
        Err(_) => return failure(503, "signup_unavailable"),
    };
    let result = (|| {
        let reservation =
            signup_intake::reserve(services.database, key, &proposed, services.vault, || {
                authorize(&proposed)
            })?;
        let version = services
            .vault
            .resolve(&reservation.vault_reference)
            .map_err(|_| Error::Unavailable)?;
        if reservation.initial {
            storage::save(services.vault, &proposed, || {
                authorize(&proposed) && authorize_secret(&version)
            })
            .map_err(|e| match e {
                storage::Error::Invalid | storage::Error::Vault(vault::Error::Invalid) => {
                    Error::Invalid
                }
                storage::Error::Vault(vault::Error::Forbidden) => Error::Forbidden,
                storage::Error::Vault(vault::Error::Unknown) => Error::OutcomeUnknown,
                _ => Error::Unavailable,
            })?;
        }
        tenant_signup_stored::run(
            services,
            &version,
            config.realm,
            config.dns,
            config.instance,
            |actual| {
                reservation.matches(actual)
                    && actual.input.org_name == proposed.input.org_name
                    && actual.input.admin_email == proposed.input.admin_email
                    && actual.input.local_account == proposed.input.local_account
                    && actual.input.plan == proposed.input.plan
                    && actual.input.password() == proposed.input.password()
                    && authorize(actual)
            },
            &mut authorize_secret,
        )
    })();
    match result {
        Ok(row) => {
            let Some(Value::String(realm)) = row.get("realm_name") else {
                return failure(503, "signup_unavailable");
            };
            let Some(Value::String(tenant)) = row.get("tenant_id") else {
                return failure(503, "signup_unavailable");
            };
            let Some(slug) = realm.strip_suffix(&format!(".{}", config.realm.domain)) else {
                return failure(503, "signup_unavailable");
            };
            response(
                201,
                Object::from([
                    (
                        "user_id".into(),
                        row.get("user_id").cloned().unwrap_or(Value::Null),
                    ),
                    ("tenant_id".into(), Value::String(tenant.clone())),
                    ("realm_name".into(), Value::String(realm.clone())),
                    (
                        "login_url".into(),
                        Value::String(format!(
                            "{}/realms/{realm}/protocol/openid-connect/auth",
                            config.public_keycloak_origin
                        )),
                    ),
                    ("spa_client_id".into(), Value::String(format!("{slug}-spa"))),
                    (
                        "instance_url".into(),
                        row.get("instance_url").cloned().unwrap_or(Value::Null),
                    ),
                    (
                        "instance_namespace".into(),
                        row.get("instance_namespace")
                            .cloned()
                            .unwrap_or(Value::Null),
                    ),
                    (
                        "provisioning_status".into(),
                        row.get("provisioning_status")
                            .cloned()
                            .unwrap_or_else(|| Value::String("identity_ready".into())),
                    ),
                ]),
            )
        }
        Err(Error::Invalid) => failure(422, "invalid_signup_input"),
        Err(Error::Forbidden) => failure(403, "signup_not_authorized"),
        Err(Error::Conflict) => failure(409, "signup_conflict"),
        Err(Error::OutcomeUnknown) => failure(503, "signup_outcome_unknown_retry_same_key"),
        Err(Error::Unavailable) => failure(503, "signup_unavailable_retry_same_key"),
    }
}
