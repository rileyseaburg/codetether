//! Normalize already-authenticated application user context for policy evaluation.
//! This module never verifies a token or turns untrusted claims into an identity.
use crate::json::{Object, Value};
use std::collections::BTreeSet;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidContext;
#[derive(Clone)]
pub struct RoleConfig {
    pub known_roles: BTreeSet<String>,
    pub self_service_default: String,
    pub keycloak_tenant_default: String,
}
impl Default for RoleConfig {
    fn default() -> Self {
        Self {
            known_roles: ["admin", "a2a-admin", "operator", "editor", "viewer", "super-admin"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            self_service_default: "editor".into(),
            keycloak_tenant_default: "editor".into(),
        }
    }
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_str().parse::<f64>() != Ok(0.0),
    }
}
fn first<'a>(fields: &'a Object, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|k| fields.get(*k))
        .find(|v| truthy(v))
}
fn optional_string(value: Option<&Value>) -> Result<Option<String>, InvalidContext> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(InvalidContext),
    }
}
fn strings(value: Option<&Value>) -> Result<Vec<String>, InvalidContext> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.clone()),
                _ => Err(InvalidContext),
            })
            .collect(),
        _ => Err(InvalidContext),
    }
}
/// Mirrors Python's input mapping for valid application contexts, with strict
/// types for identity, roles, scopes, and provenance. Resource data is supplied
/// by authoritative storage, not by the caller's request payload.
pub fn build_input(
    user: &Object,
    action: &str,
    resource: &Object,
    config: &RoleConfig,
) -> Result<Object, InvalidContext> {
    let source = if let Some(source) = first(user, &["auth_source"]) {
        optional_string(Some(source))?.ok_or(InvalidContext)?
    } else if first(user, &["spiffe_id"]).is_some() {
        "spiffe".into()
    } else if user
        .get("api_key_scopes")
        .is_some_and(|v| !matches!(v, Value::Null))
    {
        "api_key".into()
    } else if user.get("type") == Some(&Value::String("keycloak".into()))
        || first(user, &["keycloak_sub", "realm_name"]).is_some()
    {
        "keycloak".into()
    } else {
        "self-service".into()
    };
    let uid = optional_string(first(user, &["user_id", "id", "sub"]))?.unwrap_or_default();
    if uid.is_empty() {
        return Err(InvalidContext);
    }
    let tenant = optional_string(user.get("tenant_id"))?;
    let mut roles = strings(user.get("roles"))?;
    if !roles.is_empty() && source == "keycloak" {
        roles.retain(|role| {
            config.known_roles.contains(role)
                && !role.starts_with("default-roles-")
                && ![
                    "offline_access",
                    "uma_authorization",
                    "manage-account",
                    "manage-account-links",
                    "view-profile",
                ]
                .contains(&role.as_str())
        });
        if roles.is_empty() && tenant.as_ref().is_some_and(|t| !t.is_empty()) {
            roles.push(config.keycloak_tenant_default.clone());
        }
    } else if roles.is_empty() && matches!(source.as_str(), "self-service" | "api_key") {
        roles.push(config.self_service_default.clone());
    }
    let scopes = strings(first(user, &["api_key_scopes", "scopes"]))?;
    let provenance = match first(user, &["provenance", "agent_provenance"]) {
        None => Object::new(),
        Some(Value::Object(value)) => value.clone(),
        _ => return Err(InvalidContext),
    };
    let subject = Object::from([
        ("user_id".into(), Value::String(uid)),
        (
            "roles".into(),
            Value::Array(roles.into_iter().map(Value::String).collect()),
        ),
        (
            "tenant_id".into(),
            tenant.map(Value::String).unwrap_or(Value::Null),
        ),
        (
            "scopes".into(),
            Value::Array(scopes.into_iter().map(Value::String).collect()),
        ),
        ("auth_source".into(), Value::String(source)),
    ]);
    Ok(Object::from([
        ("user".into(), Value::Object(subject)),
        ("action".into(), Value::String(action.into())),
        ("resource".into(), Value::Object(resource.clone())),
        ("provenance".into(), Value::Object(provenance)),
    ]))
}
