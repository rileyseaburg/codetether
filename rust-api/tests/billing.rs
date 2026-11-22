use codetether_api::{
    billing::TokenCounts,
    json::{self, Object, Value},
};

#[test]
fn worker_usage_requires_assistant_model_and_recordable_counts() {
    use codetether_api::conversations::worker_message::usage;
    for raw in [
        r#"{"role":"user","model":"p/m","tokens":{"input":5}}"#,
        r#"{"role":"assistant","tokens":{"input":5}}"#,
        r#"{"role":"assistant","model":"p/m","tokens":{"cache":{"write":5}}}"#,
        r#"{"role":"assistant","model":"p/m","tokens":12}"#,
    ] {
        let Value::Object(message) = json::parse(raw).unwrap() else {
            panic!()
        };
        assert!(usage(&message).unwrap().is_none());
    }
    for (model, provider, name) in [
        ("p/m/version", "p", "m/version"),
        ("local", "unknown", "local"),
    ] {
        let Value::Object(message) = json::parse(&format!(r#"{{"info":{{"role":"assistant","model":"{model}"}},"tokens":{{"cache":{{"read":7}}}}}}"#)).unwrap() else { panic!() };
        let result = usage(&message).unwrap().unwrap();
        assert_eq!(result.provider, provider);
        assert_eq!(result.model, name);
        assert_eq!(result.counts.cache_read_tokens, 7);
    }
}
#[test]
fn counts_match_python_aliases_and_eligibility() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/token_counts.json")).unwrap()
    else {
        panic!()
    };
    for case in cases {
        let Value::Object(case) = case else { panic!() };
        let Value::Object(input) = &case["input"] else {
            panic!()
        };
        let counts = TokenCounts::from_object(input).unwrap();
        let actual = Object::from([
            (
                "input_tokens".into(),
                Value::from(u64::from(counts.input_tokens)),
            ),
            (
                "output_tokens".into(),
                Value::from(u64::from(counts.output_tokens)),
            ),
            (
                "reasoning_tokens".into(),
                Value::from(u64::from(counts.reasoning_tokens)),
            ),
            (
                "cache_read_tokens".into(),
                Value::from(u64::from(counts.cache_read_tokens)),
            ),
            (
                "cache_write_tokens".into(),
                Value::from(u64::from(counts.cache_write_tokens)),
            ),
        ]);
        assert_eq!(Value::Object(actual), case["counts"]);
        assert_eq!(Value::from(counts.total()), case["total"]);
        assert_eq!(Value::Bool(counts.recordable()), case["recordable"]);
    }
}
#[test]
fn malformed_counts_cannot_become_balance_credits() {
    for raw in [
        "-1",
        "2147483648",
        "1.5",
        "1e3",
        "true",
        "\"12\"",
        "[]",
        "{}",
    ] {
        for key in [
            "input",
            "output_tokens",
            "reasoningTokens",
            "cacheReadTokens",
            "cache_write_tokens",
        ] {
            let Value::Object(value) = json::parse(&format!("{{\"{key}\":{raw}}}")).unwrap() else {
                panic!()
            };
            assert!(TokenCounts::from_object(&value).is_err(), "{key}: {raw}");
        }
        let Value::Object(value) =
            json::parse(&format!("{{\"cache\":{{\"read\":{raw}}}}}")).unwrap()
        else {
            panic!()
        };
        assert!(TokenCounts::from_object(&value).is_err());
    }
}
