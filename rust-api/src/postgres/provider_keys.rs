//! Tenant/user-owned provider credentials in versioned Vault storage.
pub mod import;
pub mod probe;
use super::execution_rest::{failure, no_store};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    timestamp::Timestamp,
    vault::{Error, Store},
};
pub const PATH: &str = "/v1/agent/api-keys";
pub fn recognizes(path: &str) -> bool {
    path == PATH
        || (path.starts_with("/v1/agent/api-keys/")
            && !matches!(path, "/v1/agent/api-keys/test" | "/v1/agent/api-keys/sync"))
}
fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !matches!(value, "." | ".." | "test" | "sync")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn owner(
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    action: &str,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let text = |key| match user.get(key) {
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 1024 => Ok(s.clone()),
        _ => Err(Error::Forbidden),
    };
    let tenant = text("tenant_id")?;
    let uid = text("user_id")?;
    if user.get("auth_source") == Some(&Value::String("api_key".into())) {
        return Err(Error::Forbidden);
    }
    let resource = Object::from([
        ("tenant_id".into(), Value::String(tenant.clone())),
        ("owner_id".into(), Value::String(uid.clone())),
        ("type".into(), Value::String("provider_credentials".into())),
    ]);
    let input = build_input(&user, action, &resource, roles).map_err(|_| Error::Forbidden)?;
    if !opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unknown)?
    {
        return Err(Error::Forbidden);
    }
    Ok((tenant, uid))
}
fn directory(owner: &(String, String)) -> String {
    let encoded = json::encode(&Value::Array(vec![
        Value::String(owner.0.clone()),
        Value::String(owner.1.clone()),
    ]));
    format!(
        "provider-keys/{}",
        crate::forgejo::review_evidence::digest(encoded.as_bytes())
    )
}
fn owns(data: &Object, owner: &(String, String), provider: &str) -> bool {
    data.get("tenant_id") == Some(&Value::String(owner.0.clone()))
        && data.get("user_id") == Some(&Value::String(owner.1.clone()))
        && data.get("provider_id") == Some(&Value::String(provider.into()))
}
fn input(request: &Request) -> Result<Object, Error> {
    if request.body.len() > 16384 {
        return Err(Error::Invalid);
    }
    let types: Vec<_> = request
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("content-type"))
        .collect();
    if types.len() != 1 || types[0].value != b"application/json" {
        return Err(Error::Invalid);
    }
    let Value::Object(mut data) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if data
        .keys()
        .any(|k| !["provider_id", "api_key", "provider_name", "base_url"].contains(&k.as_str()))
    {
        return Err(Error::Invalid);
    }
    let Some(Value::String(provider)) = data.get("provider_id") else {
        return Err(Error::Invalid);
    };
    if !id(provider) {
        return Err(Error::Invalid);
    }
    let provider = provider.clone();
    let Some(Value::String(key)) = data.get("api_key") else {
        return Err(Error::Invalid);
    };
    if key.is_empty() || key.len() > 8192 || !key.bytes().all(|b| (33..=126).contains(&b)) {
        return Err(Error::Invalid);
    }
    match data.get("provider_name") {
        None | Some(Value::Null) => {
            data.insert("provider_name".into(), Value::String(provider));
        }
        Some(Value::String(s))
            if !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control) => {}
        _ => return Err(Error::Invalid),
    }
    match data.get("base_url") {
        None | Some(Value::Null) => {
            data.remove("base_url");
        }
        Some(Value::String(s))
            if s.len() <= 2048
                && s.starts_with("https://")
                && crate::identity::tenant_realm::uri(s, false, false) => {}
        _ => return Err(Error::Invalid),
    }
    Ok(data)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    store: Option<&Store>,
    now: &Timestamp,
) -> Response {
    let action = match request.method.as_str() {
        "GET" => "api_keys:read",
        "POST" => "api_keys:write",
        "DELETE" => "api_keys:delete",
        _ => return failure(405, "method_not_allowed"),
    };
    let result = (|| -> Result<Response, Error> {
        let who = owner(identity, opa, roles, action)?;
        let permit = || owner(identity, opa, roles, action).is_ok_and(|current| current == who);
        if !recognizes(request.path()) || request.target != request.path() {
            return Err(Error::Invalid);
        }
        let item = request.path().strip_prefix("/v1/agent/api-keys/");
        if item.is_some_and(|s| !id(s)) || (request.method == "DELETE") != item.is_some() {
            return Err(Error::Invalid);
        }
        if request.method != "POST" && !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let mut submitted = if request.method == "POST" {
            Some(input(request)?)
        } else {
            None
        };
        let store = store.ok_or(Error::Unknown)?;
        let prefix = directory(&who);
        if request.method == "GET" {
            let mut keys = Vec::new();
            let providers = store.list(&prefix, permit)?;
            if providers.len() > 100 {
                return Err(Error::Unknown);
            }
            for provider in providers {
                if !id(&provider) {
                    return Err(Error::Unknown);
                }
                let key = format!("{prefix}/{provider}");
                let Some(version) = store.current(&key, permit)? else {
                    continue;
                };
                let Some(secret) = store.read(&version, permit)? else {
                    continue;
                };
                let data = secret.data();
                if !owns(data, &who, &provider) {
                    return Err(Error::Forbidden);
                }
                keys.push(Value::Object(Object::from([
                    ("provider_id".into(), Value::String(provider)),
                    (
                        "provider_name".into(),
                        data.get("provider_name").cloned().ok_or(Error::Unknown)?,
                    ),
                    ("key_preview".into(), Value::String("****".into())),
                    (
                        "updated_at".into(),
                        data.get("updated_at").cloned().ok_or(Error::Unknown)?,
                    ),
                    (
                        "has_base_url".into(),
                        Value::Bool(data.contains_key("base_url")),
                    ),
                ])));
            }
            if !permit() {
                return Err(Error::Forbidden);
            }
            return Ok(no_store(Response::json(
                200,
                &Value::Object(Object::from([
                    ("keys".into(), Value::Array(keys)),
                    ("user_id".into(), Value::String(who.1.clone())),
                ])),
            )));
        }
        let provider = match &submitted {
            Some(data) => match &data["provider_id"] {
                Value::String(s) => s.clone(),
                _ => return Err(Error::Invalid),
            },
            None => item.ok_or(Error::Invalid)?.into(),
        };
        let key = format!("{prefix}/{provider}");
        let current = store.current(&key, permit)?;
        if let Some(version) = &current
            && let Some(secret) = store.read(version, permit)?
            && !owns(secret.data(), &who, &provider)
        {
            return Err(Error::Forbidden);
        }
        if let Some(ref mut data) = submitted {
            data.insert("tenant_id".into(), Value::String(who.0.clone()));
            data.insert("user_id".into(), Value::String(who.1.clone()));
            data.insert("updated_at".into(), Value::String(now.isoformat()));
            store.write(
                &key,
                data,
                current.as_ref().map_or(0, |v| v.number()),
                permit,
            )?;
        } else {
            let Some(version) = current else {
                return Ok(failure(404, "provider_key_not_found"));
            };
            store.delete(&version, permit)?;
        }
        if !permit() {
            return Err(Error::Unknown);
        }
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("provider_id".into(), Value::String(provider)),
                (
                    "message".into(),
                    Value::String(
                        if submitted.is_some() {
                            "API key saved"
                        } else {
                            "Selected API key version deleted"
                        }
                        .into(),
                    ),
                ),
            ])),
        )))
    })();
    match result {
        Ok(response) => response,
        Err(Error::Invalid) => failure(422, "invalid_provider_key_request"),
        Err(Error::Forbidden) => failure(403, "provider_key_forbidden"),
        Err(Error::Rejected(400)) => failure(409, "provider_key_write_conflict"),
        Err(_) => failure(503, "provider_key_outcome_unavailable"),
    }
}

/// Explicit operator-selected namespace and read-only worker policy.
pub fn worker_scope(tenant: &str, user: &str, mount: &str) -> Result<Object, Error> {
    if [tenant, user]
        .iter()
        .any(|s| s.is_empty() || s.len() > 1024 || s.chars().any(char::is_control))
        || mount.is_empty()
        || mount.len() > 32
        || matches!(mount, "." | "..")
        || !mount
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let path = directory(&(tenant.into(), user.into()));
    let policy = format!(
        "path \"{mount}/metadata/{path}\" {{ capabilities = [\"list\"] }}\npath \"{mount}/data/{path}/*\" {{ capabilities = [\"read\"] }}\n"
    );
    Ok(Object::from([
        ("VAULT_MOUNT".into(), Value::String(mount.into())),
        ("VAULT_SECRETS_PATH".into(), Value::String(path)),
        ("policy".into(), Value::String(policy)),
    ]))
}
pub fn retired_sync(identity: &impl IdentityVerifier, opa: &Opa, roles: &RoleConfig) -> Response {
    let Ok(initial) = owner(identity, opa, roles, "api_keys:read") else {
        return failure(403, "provider_key_forbidden");
    };
    if !owner(identity, opa, roles, "api_keys:read").is_ok_and(|current| current == initial) {
        return failure(403, "provider_key_forbidden");
    }
    no_store(Response::json(
        410,
        &Value::Object(Object::from([
            (
                "error".into(),
                Value::String("bulk_credential_sync_retired".into()),
            ),
            (
                "replacement".into(),
                Value::String("Vault KV v2 with a workload-scoped read-only policy".into()),
            ),
        ])),
    ))
}
