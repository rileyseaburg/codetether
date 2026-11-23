//! Explicitly bound model-list probes; no saved secrets, inference, or URL fallback.
use super::{id, input, owner};
use crate::postgres::execution_rest::{failure, no_store};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{self, Object, Value},
    policy::{Opa, access::IdentityVerifier, input::RoleConfig},
};
use std::{collections::BTreeSet, path::Path, time::Duration};
pub const PATH: &str = "/v1/agent/api-keys/test";
pub struct Config {
    bindings: Vec<Binding>,
}
struct Binding {
    provider: String,
    base_url: String,
    default: bool,
    client: LocalClient,
    path: String,
    auth: String,
    version: Option<String>,
    field: String,
}
impl Config {
    pub fn from_env() -> Option<Self> {
        let file = std::env::var_os("CODETETHER_PROVIDER_PROBES_FILE")?;
        Self::parse(&crate::forgejo::config::read(Path::new(&file), 32768).ok()?)
    }
    pub fn parse(raw: &str) -> Option<Self> {
        let Value::Array(items) = json::parse(raw).ok()? else {
            return None;
        };
        if items.len() > 64 {
            return None;
        }
        let mut bindings = Vec::new();
        let mut seen = BTreeSet::new();
        let mut defaults = BTreeSet::new();
        for item in items {
            let Value::Object(o) = item else {
                return None;
            };
            if o.keys().any(|k| {
                ![
                    "provider_id",
                    "base_url",
                    "default",
                    "address",
                    "path",
                    "auth",
                    "version",
                    "response_field",
                ]
                .contains(&k.as_str())
            }) {
                return None;
            }
            let text = |k| match o.get(k) {
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            };
            let provider = text("provider_id")?;
            if !id(&provider) {
                return None;
            }
            let base_url = text("base_url")?;
            if !base_url.starts_with("https://")
                || !crate::identity::tenant_realm::uri(&base_url, false, false)
            {
                return None;
            }
            let default = match o.get("default") {
                Some(Value::Bool(v)) => *v,
                _ => return None,
            };
            if !seen.insert((provider.clone(), base_url.clone()))
                || (default && !defaults.insert(provider.clone()))
            {
                return None;
            }
            let address: std::net::SocketAddr = text("address")?.parse().ok()?;
            if address.port() == 0 {
                return None;
            }
            let client = LocalClient::new(address, Duration::from_secs(10)).ok()?;
            let path = text("path")?;
            if !path.starts_with('/')
                || path.starts_with("//")
                || path.len() > 2048
                || path.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
            {
                return None;
            }
            let auth = text("auth")?;
            if !["bearer", "x-api-key", "api-key", "x-goog-api-key"].contains(&auth.as_str()) {
                return None;
            }
            let version = match o.get("version") {
                None => None,
                Some(Value::String(s))
                    if !s.is_empty()
                        && s.len() <= 64
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) =>
                {
                    Some(s.clone())
                }
                _ => return None,
            };
            let field = text("response_field")?;
            if !["data", "models"].contains(&field.as_str()) {
                return None;
            }
            bindings.push(Binding {
                provider,
                base_url,
                default,
                client,
                path,
                auth,
                version,
                field,
            });
        }
        Some(Self { bindings })
    }
}
fn result(success: bool, tested: bool, message: &str) -> Response {
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("success".into(), Value::Bool(success)),
            ("tested".into(), Value::Bool(tested)),
            ("message".into(), Value::String(message.into())),
        ])),
    ))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    opa: &Opa,
    roles: &RoleConfig,
    config: Option<&Config>,
) -> Response {
    let who = match owner(identity, opa, roles, "api_keys:write") {
        Ok(v) => v,
        Err(_) => return failure(403, "provider_probe_forbidden"),
    };
    if request.method != "POST" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH {
        return failure(422, "invalid_provider_probe_request");
    }
    let data = match input(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_provider_probe_request"),
    };
    let Some(config) = config else {
        return failure(503, "provider_probes_not_configured");
    };
    let Some(binding) = config.bindings.iter().find(|b| {
        data.get("provider_id") == Some(&Value::String(b.provider.clone()))
            && match data.get("base_url") {
                Some(Value::String(url)) => url == &b.base_url,
                None => b.default,
                _ => false,
            }
    }) else {
        return result(
            false,
            false,
            "No model-list probe is configured for this provider and base URL",
        );
    };
    let permit = || owner(identity, opa, roles, "api_keys:write").is_ok_and(|v| v == who);
    if !permit() {
        return failure(403, "provider_probe_forbidden");
    }
    let Value::String(key) = &data["api_key"] else {
        return failure(422, "invalid_provider_probe_request");
    };
    let response = binding.client.get_provider_models(
        &binding.path,
        key,
        &binding.auth,
        binding.version.as_deref(),
    );
    if !permit() {
        return failure(403, "provider_probe_forbidden");
    }
    match response {
        Ok(r) if r.status == 200 => {
            let valid = std::str::from_utf8(&r.body)
                .ok()
                .and_then(|s| json::parse(s).ok())
                .is_some_and(|v| match v {
                    Value::Object(o) => matches!(o.get(&binding.field), Some(Value::Array(_))),
                    _ => false,
                });
            if valid {
                result(
                    true,
                    true,
                    "Provider accepted the key for model listing; inference access was not tested",
                )
            } else {
                result(
                    false,
                    true,
                    "Provider returned an unexpected model-list response",
                )
            }
        }
        Ok(_) => result(
            false,
            true,
            "Provider rejected the model-list probe or returned an unavailable response",
        ),
        Err(_) => result(
            false,
            false,
            "Provider model-list probe could not be completed",
        ),
    }
}
