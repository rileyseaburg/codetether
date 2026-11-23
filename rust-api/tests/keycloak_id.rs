use codetether_api::{
    identity::keycloak_verify::TrustedIssuer,
    json::{self, Value},
};
#[test]
fn signed_id_tokens_require_nonce_client_binding_and_time() {
    let Value::Object(f) = json::parse(include_str!("fixtures/keycloak-id.json")).unwrap() else {
        panic!()
    };
    let trust = TrustedIssuer::new(
        "https://id.example/realms/test".into(),
        "test".into(),
        ["api".into(), "trusted-service".into()].into(),
        json::encode(&f["jwks"]),
        3000,
    )
    .unwrap();
    let Value::Object(tokens) = &f["tokens"] else {
        panic!()
    };
    for (name, token) in tokens.iter() {
        let Value::String(token) = token else {
            panic!()
        };
        let result = trust.verify_id(token, 1000, "client", "saved-nonce", "access-token");
        if matches!(
            name.as_str(),
            "valid" | "multiple_valid" | "without_optional"
        ) {
            let verified = result.unwrap();
            assert_eq!(verified.subject(), "test-user");
            assert_eq!(
                verified.claims()["nonce"],
                Value::String("saved-nonce".into())
            );
        } else {
            assert!(result.is_err(), "{name}");
        }
    }
    let Value::String(valid) = &tokens["valid"] else {
        panic!()
    };
    assert!(
        trust
            .verify_id(valid, 3000, "client", "saved-nonce", "access-token")
            .is_err()
    );
    assert!(
        trust
            .verify_id(valid, 1000, "client", "saved-nonce", "different-access")
            .is_err()
    );
    assert!(trust.verify(valid, 1000).is_err());
    let mut tampered = valid.clone().into_bytes();
    let offset = valid.rfind('.').unwrap() + 1;
    tampered[offset] = if tampered[offset] == b'A' { b'B' } else { b'A' };
    assert!(
        trust
            .verify_id(
                std::str::from_utf8(&tampered).unwrap(),
                1000,
                "client",
                "saved-nonce",
                "access-token"
            )
            .is_err()
    );
}
