use codetether_api::{
    conversations::transcript,
    json::{self, Object, Value},
};
fn obj(v: &Value) -> &Object {
    let Value::Object(v) = v else { panic!() };
    v
}
#[test]
fn standalone_html_matches_python_and_never_expands_user_placeholders() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/transcript_html.json")).unwrap()
    else {
        panic!()
    };
    for (i, case) in cases.iter().enumerate() {
        let case = obj(case);
        let session = match &case["session"] {
            Value::String(s) => Some(s.as_str()),
            Value::Null => None,
            _ => panic!(),
        };
        let Value::Array(messages) = &case["messages"] else {
            panic!()
        };
        let messages: Vec<_> = messages.iter().map(|v| obj(v).clone()).collect();
        let actual = transcript::render(obj(&case["task"]), session, &messages).unwrap();
        let Value::String(expected) = &case["expected"] else {
            panic!()
        };
        assert_eq!(&actual, expected, "case {i}");
        assert!(!actual.contains("secret-value"));
        assert!(!actual.contains("<script>"));
    }
}
#[test]
fn redaction_covers_all_legacy_credential_keys_at_any_depth() {
    for key in [
        "authorization",
        "cookie",
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "private_key",
        "access_token",
        "refresh_token",
    ] {
        let input = Value::Array(vec![Value::Object(Object::from([(
            key.to_uppercase(),
            Value::String("private-value".into()),
        )]))]);
        let redacted = json::encode(&transcript::redact(&input));
        assert!(!redacted.contains("private-value"));
        assert!(redacted.contains("[REDACTED]"));
    }
}
