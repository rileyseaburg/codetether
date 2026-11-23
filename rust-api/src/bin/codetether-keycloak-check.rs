//! Bounded Keycloak transport diagnostics through an operator-configured gateway.
use codetether_api::{
    http::client::LocalClient,
    identity::{
        jwt::UnverifiedToken,
        keycloak_service_account::{self, Account},
    },
    json::{self, Object, Value},
};
use std::{net::SocketAddr, process::ExitCode, time::Duration};

fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{name} is required"))
}
fn realm(value: String) -> Result<String, String> {
    if value.is_empty()
        || value.len() > 255
        || matches!(value.as_str(), "." | "..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
    {
        return Err("invalid Keycloak realm".into());
    }
    Ok(value)
}
fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: codetether-keycloak-check [--service-token]\n\nRequires KEYCLOAK_GATEWAY_ADDR (loopback HTTP gateway), KEYCLOAK_REALM and KEYCLOAK_ISSUER. The gateway must terminate verified upstream TLS and preserve /realms paths. No redirects or automatic retries.\n\n--service-token additionally requires KEYCLOAK_PROVISIONER_CLIENT_ID and KEYCLOAK_PROVISIONER_CLIENT_SECRET; KEYCLOAK_PROVISIONER_REALM defaults to KEYCLOAK_REALM. It issues a client-credentials token and inspects its issuer without verifying its signature. This is a transport diagnostic, not authentication or a user-login test. No credentials or token contents are printed."
        );
        return Ok(());
    }
    let service_token = match args.as_slice() {
        [] => false,
        [arg] if arg == "--service-token" => true,
        _ => return Err("unknown argument; use --help".into()),
    };
    let address: SocketAddr = required("KEYCLOAK_GATEWAY_ADDR")?
        .parse()
        .map_err(|_| "invalid KEYCLOAK_GATEWAY_ADDR")?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("KEYCLOAK_GATEWAY_ADDR must be a nonzero loopback address".into());
    }
    let target_realm = realm(required("KEYCLOAK_REALM")?)?;
    let expected = required("KEYCLOAK_ISSUER")?
        .trim_end_matches('/')
        .to_owned();
    if expected.len() > 2048
        || !expected.starts_with("https://")
        || expected
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("KEYCLOAK_ISSUER must be a bounded HTTPS issuer".into());
    }
    // Read all requested credentials before performing any network operation.
    let account = if service_token {
        let token_realm = match std::env::var("KEYCLOAK_PROVISIONER_REALM") {
            Ok(v) => realm(v)?,
            Err(std::env::VarError::NotPresent) => target_realm.clone(),
            Err(_) => return Err("invalid KEYCLOAK_PROVISIONER_REALM".into()),
        };
        Some((
            token_realm,
            required("KEYCLOAK_PROVISIONER_CLIENT_ID")?,
            required("KEYCLOAK_PROVISIONER_CLIENT_SECRET")?,
        ))
    } else {
        None
    };
    let gateway =
        LocalClient::new(address, Duration::from_secs(15)).map_err(|_| "invalid gateway")?;
    let response = gateway
        .get_json(&format!(
            "/realms/{target_realm}/.well-known/openid-configuration"
        ))
        .map_err(|_| "Keycloak discovery transport failed")?;
    if response.status != 200 {
        return Err(format!(
            "Keycloak discovery returned HTTP {}",
            response.status
        ));
    }
    let Value::Object(discovery) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| "invalid discovery response")?)
            .map_err(|_| "invalid discovery response")?
    else {
        return Err("invalid discovery response".into());
    };
    if discovery.get("issuer") != Some(&Value::String(expected.clone())) {
        return Err("Keycloak discovery issuer mismatch".into());
    }
    if let Some((token_realm, client_id, secret)) = account {
        let token = keycloak_service_account::exchange(
            &gateway,
            Account {
                realm: &token_realm,
                client_id: &client_id,
                secret: &secret,
            },
            || true,
        )
        .map_err(|_| "Keycloak service-token exchange failed")?;
        let parsed = UnverifiedToken::parse(token.bearer().map_err(|_| "service token expired")?)
            .map_err(|_| "invalid service-token envelope")?;
        if parsed.unverified_claims().get("iss") != Some(&Value::String(expected)) {
            return Err("Keycloak service-token issuer mismatch".into());
        }
    }
    println!(
        "{}",
        json::encode(&Value::Object(Object::from([
            ("discovery_issuer_matches".into(), Value::Bool(true)),
            (
                "service_token_issuer_inspected".into(),
                Value::Bool(service_token)
            ),
            ("signature_verified".into(), Value::Bool(false)),
            ("user_login_attempted".into(), Value::Bool(false)),
        ])))
    );
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codetether-keycloak-check: {error}");
            ExitCode::FAILURE
        }
    }
}
