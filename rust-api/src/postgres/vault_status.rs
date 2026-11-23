//! Operator-bound Vault diagnostics. Caller input never selects a secret or host.
use super::{
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{self, Value},
    policy::access::IdentityVerifier,
    vault::{Error, Store},
};
use std::{path::Path, time::Duration};
pub const PATH: &str = "/v1/agent/vault/status";
pub fn configured_store() -> Option<Store> {
    configured_store_for("CODETETHER_PROVIDER_VAULT_FILE")
}
pub fn configured_store_for(variable: &str) -> Option<Store> {
    let file = std::env::var_os(variable)?;
    let raw = crate::forgejo::config::read(Path::new(&file), 8192).ok()?;
    parse(&raw, |p| crate::forgejo::config::read(p, 4096).ok())
}
fn parse(raw: &str, mut read: impl FnMut(&Path) -> Option<String>) -> Option<Store> {
    let Value::Object(o) = json::parse(raw).ok()? else {
        return None;
    };
    if o.len() != 3
        || o.keys()
            .any(|k| !["address", "token_file", "mount"].contains(&k.as_str()))
    {
        return None;
    }
    let text = |key| match o.get(key) {
        Some(Value::String(v)) if !v.is_empty() => Some(v.as_str()),
        _ => None,
    };
    let address: std::net::SocketAddr = text("address")?.parse().ok()?;
    if address.port() == 0 {
        return None;
    }
    let client = LocalClient::new(address, Duration::from_secs(5)).ok()?;
    let path = Path::new(text("token_file")?);
    if !path.is_absolute() {
        return None;
    }
    let token = read(path)?;
    Store::new(
        client,
        token.trim_end_matches(['\r', '\n']).into(),
        text("mount")?.into(),
    )
    .ok()
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    store: Option<&Store>,
) -> Response {
    let initial = match queue_runs::authorize(identity, &services, "api_keys:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.path() != PATH {
        return failure(404, "not_found");
    }
    if request.method != "GET" {
        return failure(405, "method_not_allowed");
    }
    if request.target != PATH || !request.body.is_empty() {
        return failure(422, "invalid_vault_status_request");
    }
    let Some(store) = store else {
        return failure(503, "provider_vault_not_configured");
    };
    match store.status(|| {
        queue_runs::authorize(identity, &services, "api_keys:read").is_ok_and(|v| v == initial)
    }) {
        Ok(status) => no_store(Response::json(200, &Value::Object(status))),
        Err(Error::Forbidden) => failure(403, "vault_status_forbidden"),
        Err(_) => failure(503, "vault_status_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configuration_is_explicit_local_and_strict() {
        for raw in [
            r#"{}"#,
            r#"{"address":"192.168.1.2:8200","token_file":"/token","mount":"secret"}"#,
            r#"{"address":"127.0.0.1:8200","token_file":"token","mount":"secret"}"#,
            r#"{"address":"127.0.0.1:0","token_file":"/token","mount":"secret"}"#,
        ] {
            assert!(parse(raw, |_| panic!("invalid configuration read a token")).is_none());
        }
        assert!(
            parse(
                r#"{"address":"127.0.0.1:8200","token_file":"/token","mount":"secret"}"#,
                |_| Some("fixture\n".into())
            )
            .is_some()
        );
    }
}
