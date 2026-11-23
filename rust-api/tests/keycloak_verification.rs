use codetether_api::{
    identity::{
        jwt, keycloak,
        keycloak_verify::{Error, TrustedIssuer},
    },
    json::{self, Object, Value},
};
use std::{collections::BTreeSet, path::Path};
fn fixture() -> Object {
    let Value::Object(value) =
        json::parse(include_str!("fixtures/keycloak-verification.json")).unwrap()
    else {
        panic!("fixture");
    };
    value
}
fn token<'a>(fixture: &'a Object, name: &str) -> &'a str {
    let Value::Object(tokens) = &fixture["tokens"] else {
        panic!("tokens");
    };
    let Value::String(token) = &tokens[name] else {
        panic!("token");
    };
    token
}
fn audiences() -> BTreeSet<String> {
    BTreeSet::from(["test-api".into()])
}
fn issuer(jwks: String) -> TrustedIssuer {
    TrustedIssuer::new(
        "https://keycloak.example/realms/test".into(),
        "test".into(),
        audiences(),
        jwks,
        2000,
    )
    .unwrap()
}
#[test]
fn verifies_signature_issuer_claims_and_bearer_purpose_together() {
    let f = fixture();
    let trust = issuer(json::encode(&f["jwks"]));
    let valid = trust.verify(token(&f, "valid"), 1000).unwrap();
    assert_eq!(valid.subject(), "synthetic-user");
    assert_eq!(valid.realm(), "test");
    assert_eq!(valid.claims()["typ"], Value::String("Bearer".into()));
    assert!(trust.verify(token(&f, "azp_only"), 1000).is_ok());
    for (name, error) in [
        ("foreign_issuer", Error::Claims(keycloak::Error::Issuer)),
        ("foreign_audience", Error::Claims(keycloak::Error::Audience)),
        ("expired", Error::Claims(keycloak::Error::Expiration)),
        ("future", Error::Claims(keycloak::Error::NotYetValid)),
        ("missing_exp", Error::Claims(keycloak::Error::Expiration)),
        ("string_exp", Error::Claims(keycloak::Error::Expiration)),
        ("missing_type", Error::Purpose),
        ("id_token", Error::Purpose),
        ("refresh_token", Error::Purpose),
        ("dpop_token", Error::Purpose),
        ("confirmation", Error::Purpose),
        ("missing_subject", Error::Subject),
        ("empty_subject", Error::Subject),
    ] {
        assert_eq!(
            trust.verify(token(&f, name), 1000).err(),
            Some(error),
            "{name}"
        );
    }
    let other = issuer(json::encode(&f["other_jwks"]));
    assert_eq!(
        other.verify(token(&f, "valid"), 1000).err(),
        Some(Error::Token(jwt::Error::Signature))
    );
    assert_eq!(
        trust.verify(token(&f, "valid"), 2000).err(),
        Some(Error::KeysExpired)
    );
    assert!(trust.verify(token(&f, "valid"), 1999).is_ok());
}
#[test]
fn trusted_key_snapshot_requires_explicit_valid_configuration() {
    let f = fixture();
    let jwks = json::encode(&f["jwks"]);
    assert!(
        TrustedIssuer::new(
            "https://keycloak.example/realms/other".into(),
            "test".into(),
            audiences(),
            jwks.clone(),
            2000
        )
        .is_err()
    );
    assert!(
        TrustedIssuer::new(
            "https://keycloak.example/realms/test".into(),
            "test".into(),
            BTreeSet::new(),
            jwks.clone(),
            2000
        )
        .is_err()
    );
    assert!(
        TrustedIssuer::new(
            "https://keycloak.example/realms/test".into(),
            "test".into(),
            audiences(),
            "{\"keys\":[]}".into(),
            2000
        )
        .is_err()
    );
    let Value::Object(keys) = &f["jwks"] else {
        panic!();
    };
    let Value::Array(keys) = &keys["keys"] else {
        panic!();
    };
    let duplicate = json::encode(&Value::Object(Object::from([(
        "keys".into(),
        Value::Array(vec![keys[0].clone(), keys[0].clone()]),
    )])));
    assert!(
        TrustedIssuer::new(
            "https://keycloak.example/realms/test".into(),
            "test".into(),
            audiences(),
            duplicate,
            2000
        )
        .is_err()
    );
    assert!(
        TrustedIssuer::from_file(
            "https://keycloak.example/realms/test".into(),
            "test".into(),
            audiences(),
            Path::new("relative.json"),
            2000
        )
        .is_err()
    );
}
#[test]
fn file_snapshot_is_bounded_and_has_no_automatic_stale_fallback() {
    let f = fixture();
    let path = std::env::temp_dir().join(format!(
        "ct-jwks-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let load = || {
        TrustedIssuer::from_file(
            "https://keycloak.example/realms/test".into(),
            "test".into(),
            audiences(),
            &path,
            2000,
        )
    };
    std::fs::write(&path, json::encode(&f["jwks"])).unwrap();
    let snapshot = load().unwrap();
    assert!(snapshot.verify(token(&f, "valid"), 1000).is_ok());
    let replacement = path.with_extension("replacement");
    std::fs::write(&replacement, json::encode(&f["other_jwks"])).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    assert_eq!(
        snapshot.verify(token(&f, "valid"), 1000).err(),
        Some(Error::Token(jwt::Error::Signature))
    );
    std::fs::write(&path, "invalid JSON").unwrap();
    assert_eq!(
        snapshot.verify(token(&f, "valid"), 1000).err(),
        Some(Error::Configuration)
    );
    std::fs::write(&path, vec![b' '; 262145]).unwrap();
    assert_eq!(load().err(), Some(Error::Configuration));
    assert_eq!(
        snapshot.verify(token(&f, "valid"), 1000).err(),
        Some(Error::Configuration)
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(load().err(), Some(Error::KeysUnavailable));
    assert_eq!(
        snapshot.verify(token(&f, "valid"), 1000).err(),
        Some(Error::KeysUnavailable)
    );
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        snapshot.verify(token(&f, "valid"), 1000).err(),
        Some(Error::KeysUnavailable)
    );
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, json::encode(&f["jwks"])).unwrap();
    assert!(snapshot.verify(token(&f, "valid"), 1000).is_ok());
    assert_eq!(
        snapshot.verify(token(&f, "valid"), 2000).err(),
        Some(Error::KeysExpired)
    );
    std::fs::remove_file(&path).unwrap();
}
