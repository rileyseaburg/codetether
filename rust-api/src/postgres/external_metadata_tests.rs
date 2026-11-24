//! External task metadata cannot confer server automation or identity authority.
use super::*;

fn object(raw: &str) -> Object {
    let Value::Object(value) = json::parse(raw).unwrap() else {
        panic!("object")
    };
    value
}

#[test]
fn external_metadata_rejects_all_legacy_trust_claims_without_mutating_input() {
    let base = object(r#"{"workspace_id":"workspace","title":"Task","prompt":"Do work"}"#);
    let user = object(r#"{"tenant_id":"tenant","user_id":"user"}"#);
    let forged = object(include_str!("../../tests/fixtures/external_metadata.json"));
    let config = routing::Config::default();
    for (key, value) in forged.iter() {
        let mut body = base.clone();
        body.insert(key.clone(), value.clone());
        let original = body.clone();
        assert!(prepare(&body, &user, &config).is_err(), "accepted {key}");
        assert_eq!(body, original);
    }
    for value in [
        Value::Null,
        Value::Object(Object::new()),
        Value::Object(forged),
    ] {
        let mut body = base.clone();
        body.insert("metadata".into(), value);
        assert!(prepare(&body, &user, &config).is_err());
    }
    let (_, prepared) = prepare(&base, &user, &config).unwrap();
    let Value::Object(metadata) = &prepared.arguments["metadata"] else {
        panic!("metadata")
    };
    assert_eq!(metadata["tenant_id"], Value::String("tenant".into()));
    assert_eq!(metadata["user_id"], Value::String("user".into()));
    assert!(!metadata.contains_key("source"));
    assert!(!metadata.contains_key("post_clone_task"));
}
