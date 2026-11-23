use codetether_api::{
    http::{Header, Request, Response},
    json::{self, Value},
    mcp::authorization::{Config, MCP, ROOT},
};
fn request(path: &str) -> Request {
    Request {
        method: "GET".into(),
        target: path.into(),
        headers: vec![Header {
            name: "host".into(),
            value: b"attacker.example".into(),
        }],
        trailers: vec![],
        body: vec![],
    }
}
fn config() -> Config {
    Config::new(
        "https://api.example:8443".into(),
        "https://auth.example/realms/test".into(),
    )
    .unwrap()
}
#[test]
fn resource_metadata_uses_exact_configured_resources_and_issuer() {
    for (path, resource) in [
        (ROOT, "https://api.example:8443"),
        (MCP, "https://api.example:8443/mcp"),
    ] {
        let r = config().respond(&request(path));
        assert_eq!(r.status, 200);
        let Value::Object(v) = json::parse(std::str::from_utf8(&r.body).unwrap()).unwrap() else {
            panic!()
        };
        assert_eq!(v["resource"], Value::String(resource.into()));
        assert_eq!(
            v["authorization_servers"],
            Value::Array(vec![Value::String(
                "https://auth.example/realms/test".into()
            )])
        );
        assert_eq!(
            v["bearer_methods_supported"],
            Value::Array(vec![Value::String("header".into())])
        );
        assert!(!String::from_utf8_lossy(&r.body).contains("attacker.example"));
    }
    assert_eq!(
        config()
            .respond(&request(&format!("{ROOT}/unknown")))
            .status,
        404
    );
    assert_eq!(
        config()
            .respond(&request(&format!("{MCP}?host=attacker")))
            .status,
        422
    );
    let mut r = request(MCP);
    r.method = "POST".into();
    assert_eq!(config().respond(&r).status, 405);
}
#[test]
fn discovery_challenge_only_changes_unauthorized_responses() {
    for status in [200, 401, 403, 503] {
        let mut r = Response {
            status,
            headers: vec![],
            body: vec![],
        };
        config().challenge(&mut r);
        if status == 401 {
            assert_eq!(r.headers,vec![("WWW-Authenticate".into(),"Bearer resource_metadata=\"https://api.example:8443/.well-known/oauth-protected-resource/mcp\"".into())]);
        } else {
            assert!(r.headers.is_empty());
        }
    }
}
#[test]
fn configuration_rejects_unsafe_or_ambiguous_identifiers() {
    for value in [
        "http://api.example",
        "https://user@api.example",
        "https://api.example/",
        "https://api.example?x=1",
        "https://api.example#x",
        "https://api.example\r\nInjected: true",
        "https://api.example\"",
        "https://api.example\\path",
    ] {
        assert!(
            Config::new(value.into(), "https://auth.example/realms/test".into()).is_err(),
            "{value}"
        );
    }
    for value in [
        "http://auth.example",
        "https://auth.example/realms/test?x=1",
        "https://auth.example/#fragment",
    ] {
        assert!(Config::new("https://api.example".into(), value.into()).is_err());
    }
}

#[test]
fn retired_issuer_points_to_provider_without_redirecting_credentials() {
    use codetether_api::mcp::authorization::legacy_issuer;
    for path in [
        "/oauth/authorize",
        "/oauth/token",
        "/oauth/register",
        "/oauth/revoke",
        "/.well-known/openid-configuration",
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-authorization-server/mcp",
    ] {
        assert!(legacy_issuer(path));
    }
    assert!(!legacy_issuer("/oauth/unknown"));
    assert!(!legacy_issuer(MCP));
    let response = config().retired_issuer_response();
    assert_eq!(response.status, 410);
    assert!(
        !response
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("location"))
    );
    assert!(
        response
            .headers
            .iter()
            .any(|(name, value)| name == "Cache-Control" && value == "no-store")
    );
    let Value::Object(body) = json::parse(std::str::from_utf8(&response.body).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        body["authorization_server"],
        Value::String("https://auth.example/realms/test".into())
    );
    assert_eq!(
        body["resource_metadata"],
        Value::String("https://api.example:8443/.well-known/oauth-protected-resource/mcp".into())
    );
}
