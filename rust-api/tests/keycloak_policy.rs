use codetether_api::{
    identity::keycloak::{self, ClaimsPolicy, Error},
    json::{self, Object, Value},
};
fn object(value: &Value) -> &Object {
    let Value::Object(value) = value else {
        panic!()
    };
    value
}
fn string(value: &Value) -> &str {
    let Value::String(value) = value else {
        panic!()
    };
    value
}
fn policy() -> ClaimsPolicy {
    ClaimsPolicy {
        configured_issuer: "https://public.example/realms/default".into(),
        transport_url: "http://keycloak:8080".into(),
        default_realm: "default".into(),
        audiences: keycloak::allowed_audiences("", "app"),
    }
}
#[test]
fn issuer_and_audience_helpers_match_python_for_well_typed_claims() {
    let fixture = json::parse(include_str!("fixtures/keycloak_policy.json")).unwrap();
    let fixture = object(&fixture);
    let Value::Array(issuers) = &fixture["issuers"] else {
        panic!()
    };
    assert_eq!(issuers.len(), 9);
    for case in issuers {
        let case = object(case);
        assert_eq!(
            keycloak::issuer_for_realm(
                string(&case["configured"]),
                string(&case["transport"]),
                string(&case["realm"])
            )
            .unwrap(),
            string(&case["expected"])
        );
    }
    let Value::Array(audiences) = &fixture["audiences"] else {
        panic!()
    };
    assert_eq!(audiences.len(), 36);
    for case in audiences {
        let case = object(case);
        let allowed =
            keycloak::allowed_audiences(string(&case["configured"]), string(&case["default"]));
        assert_eq!(
            Value::Array(allowed.iter().cloned().map(Value::String).collect()),
            case["allowed"]
        );
        assert_eq!(
            Value::Bool(keycloak::audience_allowed(object(&case["claims"]), &allowed).unwrap()),
            case["expected"]
        );
    }
}
#[test]
fn realm_selection_cannot_redirect_key_fetches_or_traverse_paths() {
    let policy = policy();
    for issuer in [
        "https://evil.example/realms/default",
        "https://public.example.evil/realms/default",
        "https://public.example/realms/..",
        "https://public.example/realms/%2e%2e",
        "https://public.example/realms/name?key=other",
        "https://public.example/realms/name/child",
        "https://public.example/realms/",
    ] {
        let claims = Object::from([("iss".into(), Value::String(issuer.into()))]);
        assert!(policy.select_realm(&claims).is_err());
    }
    let claims = Object::from([(
        "iss".into(),
        Value::String("https://public.example/realms/customer-one".into()),
    )]);
    assert_eq!(policy.select_realm(&claims).unwrap(), "customer-one");
    assert_eq!(policy.transport_url, "http://keycloak:8080");
}
#[test]
fn claim_policy_rejects_expired_missing_and_wrongly_typed_dates_and_audiences() {
    let policy = policy();
    let claims = json::parse(
        r#"{"iss":"https://public.example/realms/default","aud":"app","exp":200,"nbf":100}"#,
    )
    .unwrap();
    let claims = object(&claims);
    assert_eq!(policy.check_claims(claims, 100), Ok("default".into()));
    assert_eq!(policy.check_claims(claims, 200), Err(Error::Expiration));
    assert_eq!(policy.check_claims(claims, 99), Err(Error::NotYetValid));
    for expiry in [
        Value::Null,
        Value::Bool(true),
        Value::String("200".into()),
        json::parse("200.1").unwrap(),
    ] {
        let mut changed = claims.clone();
        changed.insert("exp".into(), expiry);
        assert_eq!(policy.check_claims(&changed, 100), Err(Error::Expiration));
    }
    let mut missing = claims.clone();
    missing.remove("exp");
    assert_eq!(policy.check_claims(&missing, 100), Err(Error::Expiration));
    for audience in [
        json::parse(r#"{"app":true}"#).unwrap(),
        json::parse(r#"["app",1]"#).unwrap(),
        Value::Bool(true),
    ] {
        let mut changed = claims.clone();
        changed.insert("aud".into(), audience);
        assert_eq!(policy.check_claims(&changed, 100), Err(Error::Audience));
    }
}
