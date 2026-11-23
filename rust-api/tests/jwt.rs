use codetether_api::{
    identity::jwt::{Error, UnverifiedToken},
    json::{self, Object, Value},
};
fn fixture() -> Object {
    let Value::Object(value) = json::parse(include_str!("fixtures/rs256.json")).unwrap() else {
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
fn b64(bytes: &[u8]) -> String {
    let chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for shift in (0..=3).rev().take(chunk.len() + 1) {
            out.push(chars[((n >> (shift * 6)) & 63) as usize] as char);
        }
    }
    out
}
fn token(header: &str, claims: &str) -> String {
    format!(
        "{}.{}.{}",
        b64(header.as_bytes()),
        b64(claims.as_bytes()),
        b64(&[1; 256])
    )
}
#[test]
fn parses_openssl_fixture_preserving_exact_signature_input() {
    let fixture = fixture();
    let token = UnverifiedToken::parse(string(&fixture["token"])).unwrap();
    assert_eq!(
        token.signing_input(),
        string(&fixture["signing_input"]).as_bytes()
    );
    assert_eq!(
        Value::Object(token.unverified_claims().clone()),
        fixture["claims"]
    );
    assert_eq!(token.signature().len(), 256);
    let key = token.select_key(&json::encode(&fixture["jwks"])).unwrap();
    assert_eq!(key.modulus().len(), 256);
    assert_eq!(key.exponent(), &[1, 0, 1]);
    token.verify_signature(&key).unwrap();
}
#[test]
fn rejects_algorithm_confusion_embedded_keys_and_duplicate_fields() {
    for header in [
        r#"{"alg":"none","kid":"key"}"#,
        r#"{"alg":"HS256","kid":"key"}"#,
        r#"{"alg":"RS256"}"#,
        r#"{"alg":"RS256","kid":"key","jku":"https://evil.example/keys"}"#,
        r#"{"alg":"RS256","kid":"key","jwk":{}}"#,
        r#"{"alg":"RS256","kid":"key","crit":["b64"],"b64":false}"#,
        r#"{"alg":"RS256","alg":"HS256","kid":"key"}"#,
    ] {
        assert!(UnverifiedToken::parse(&token(header, "{}")).is_err());
    }
    assert!(
        UnverifiedToken::parse(&token(
            r#"{"alg":"RS256","kid":"key"}"#,
            r#"{"sub":"one","sub":"two"}"#
        ))
        .is_err()
    );
}
#[test]
fn rejects_noncanonical_encoding_segment_counts_and_limits() {
    let fixture = fixture();
    let valid = string(&fixture["token"]);
    assert!(UnverifiedToken::parse(&format!("{valid}.extra")).is_err());
    assert!(UnverifiedToken::parse(&format!("{valid}=")).is_err());
    assert!(UnverifiedToken::parse(&format!(" {valid}")).is_err());
    assert!(matches!(
        UnverifiedToken::parse(&"a".repeat(65537)),
        Err(Error::Limit)
    ));
    let signing = string(&fixture["signing_input"]);
    let mut signature = b64(&[1; 256]);
    // A final 2-character quartet has four unused bits, which must be zero.
    signature.pop();
    signature.push('R');
    assert!(UnverifiedToken::parse(&format!("{signing}.{signature}")).is_err());
}
#[test]
fn trusted_jwks_selection_rejects_ambiguous_or_wrong_purpose_keys() {
    let fixture = fixture();
    let token = UnverifiedToken::parse(string(&fixture["token"])).unwrap();
    let Value::Object(jwks) = &fixture["jwks"] else {
        panic!()
    };
    let Value::Array(keys) = &jwks["keys"] else {
        panic!()
    };
    let Value::Object(key) = &keys[0] else {
        panic!()
    };
    let wrap = |keys: Vec<Value>| {
        json::encode(&Value::Object(Object::from([(
            "keys".into(),
            Value::Array(keys),
        )])))
    };
    assert!(
        token
            .select_key(&wrap(vec![keys[0].clone(), keys[0].clone()]))
            .is_err()
    );
    for (field, value) in [
        ("use", Value::String("enc".into())),
        ("alg", Value::String("HS256".into())),
        ("kty", Value::String("EC".into())),
        ("e", Value::String("Ag".into())),
        ("n", Value::String(b64(&[255; 128]))),
        ("d", Value::String("private".into())),
        ("key_ops", json::parse(r#"["sign"]"#).unwrap()),
    ] {
        let mut changed = key.clone();
        changed.insert(field.into(), value);
        assert!(
            token
                .select_key(&wrap(vec![Value::Object(changed)]))
                .is_err(),
            "{field}"
        );
    }
}

#[test]
fn verifies_independent_rsa_signatures_and_rejects_malformed_padding() {
    let Value::Array(fixtures) = json::parse(include_str!("fixtures/rs256-verification.json")).unwrap() else {panic!("fixtures");};
    for fixture in fixtures {
        let Value::Object(fixture) = fixture else {panic!("fixture");};
        let label=string(&fixture["label"]);
        let source=string(&fixture["token"]);
        let valid=UnverifiedToken::parse(source).unwrap();
        let key=valid.select_key(&json::encode(&fixture["jwks"])).unwrap();
        assert_eq!(valid.verify_signature(&key),Ok(()),"{label}");
        let Value::Array(invalid)=&fixture["invalid"] else {panic!("invalid fixtures");};
        for entry in invalid {
            let Value::Object(entry)=entry else {panic!("invalid fixture");};
            let token=UnverifiedToken::parse(string(&entry["token"])).unwrap();
            assert_eq!(token.verify_signature(&key),Err(Error::Signature),"{label}: {}",string(&entry["name"]));
        }
        let parts:Vec<_>=source.split('.').collect();
        let tampered=format!("{}.{}.{}",parts[0],b64(br#"{"sub":"different-user"}"#),parts[2]);
        assert_eq!(UnverifiedToken::parse(&tampered).unwrap().verify_signature(&key),Err(Error::Signature));
    }
}
