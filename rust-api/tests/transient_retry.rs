use codetether_api::{
    json::{self, Object, Value},
    retry::{self, Policy},
};
fn text(value: &Value) -> Option<&str> {
    match value {
        Value::String(s) => Some(s),
        _ => None,
    }
}
#[test]
fn transient_retry_and_session_continuity_match_python() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/transient_retry.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(c) = case else { panic!() };
        let Value::Object(metadata) = &c["metadata"] else {
            panic!()
        };
        let policy = Policy::from_setting(text(&c["setting"]));
        let error = text(&c["error"]);
        assert_eq!(policy.max_attempts(), c["max"], "max {index}");
        assert_eq!(
            retry::attempts_used(metadata).unwrap(),
            c["used"],
            "used {index}"
        );
        assert_eq!(
            retry::is_permanent_failure(error),
            c["permanent"] == Value::Bool(true),
            "permanent {index}"
        );
        assert_eq!(
            retry::is_transient_failure(error),
            c["transient"] == Value::Bool(true),
            "transient {index}"
        );
        assert_eq!(
            Value::Object(retry::next_metadata(metadata, error).unwrap()),
            c["next"],
            "next {index}"
        );
        assert_eq!(
            retry::resume_target(metadata)
                .map(Value::String)
                .unwrap_or(Value::Null),
            c["resume"],
            "resume {index}"
        );
        let plan = policy
            .plan(text(&c["status"]).unwrap(), error, metadata)
            .unwrap();
        assert_eq!(
            plan.is_some(),
            c["requeue"] == Value::Bool(true),
            "requeue {index}"
        );
        if let Some(plan) = plan {
            assert_eq!(Value::Object(plan.metadata), c["next"]);
            assert_eq!(Value::from(u64::from(plan.delay_seconds)), c["delay"]);
        }
    }
}
#[test]
fn backoff_is_bounded_and_nonfinite_attempts_are_rejected() {
    for (attempt, delay) in [
        (-10, 30),
        (0, 30),
        (1, 30),
        (2, 60),
        (3, 120),
        (4, 240),
        (5, 480),
        (6, 600),
        (i64::MAX, 600),
    ] {
        assert_eq!(retry::backoff_seconds(attempt), delay);
    }
    let metadata = Object::from([(
        "transient_retry_attempts".into(),
        json::parse("1e999").unwrap(),
    )]);
    assert!(retry::attempts_used(&metadata).is_err());
    assert!(
        Policy::default()
            .plan("failed", Some("service unavailable"), &metadata)
            .is_err()
    );
}

#[test]
fn observed_stream_failures_retry_but_permanent_provider_errors_do_not() {
    for error in [
        "Error: SSE stream error: error decoding response body",
        "SSE stream error: connection closed",
        "error decoding response body",
        "unexpected EOF while reading stream",
        "incomplete message received",
        "Error: codex-retryable: Our servers are currently overloaded. Please try again later.",
        "stream error (503 Service Unavailable)",
        "Bad Gateway",
        "API error after 5 attempts: 429 Too Many Requests",
        "connection reset by peer",
        "codex-retryable: stream closed before response.completed",
        "idle timeout waiting for websocket",
    ] {
        assert!(!retry::is_permanent_failure(Some(error)), "{error}");
        assert!(
            Policy::default()
                .plan("failed", Some(error), &Object::new())
                .unwrap()
                .is_some(),
            "{error}"
        );
    }
    for error in [
        r#"Non-retryable provider error: 429 {"error":{"code":"1309","message":"package has expired"}}"#,
        "DeepSeek API error: Insufficient Balance",
        "OpenRouter API error: Insufficient credits",
        "stream error (402 Payment Required)",
        "Google Gemini API error: 403 PERMISSION_DENIED",
        "OpenAI Codex ChatGPT backend is disabled.",
        "Error: provider rejected prompt as too long after RLM compaction",
        "account has been suspended",
        "package has expired",
    ] {
        assert!(retry::is_permanent_failure(Some(error)), "{error}");
        assert!(!retry::is_transient_failure(Some(error)), "{error}");
        assert!(
            Policy::default()
                .plan("failed", Some(error), &Object::new())
                .unwrap()
                .is_none(),
            "{error}"
        );
    }
}

#[test]
fn repeated_retries_keep_the_original_resume_target_and_stop_at_budget() {
    let mut metadata = Object::from([
        (
            "worker_session_id".into(),
            Value::String("sess-original".into()),
        ),
        ("session_id".into(), Value::String("task-transcript".into())),
        ("repo".into(), Value::String("owner/repo".into())),
    ]);
    let error = Some("SSE stream error: error decoding response body");
    for attempt in 1_u64..=3 {
        let plan = Policy::default()
            .plan("failed", error, &metadata)
            .unwrap()
            .unwrap();
        metadata = plan.metadata;
        assert_eq!(metadata[retry::ATTEMPT_KEY], Value::from(attempt));
        assert_eq!(
            metadata[retry::RESUME_KEY],
            Value::String("sess-original".into())
        );
        assert_eq!(metadata["repo"], Value::String("owner/repo".into()));
        metadata.insert(
            "worker_session_id".into(),
            Value::String("sess-later".into()),
        );
    }
    assert!(
        Policy::default()
            .plan("failed", error, &metadata)
            .unwrap()
            .is_none()
    );
}
