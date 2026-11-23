use codetether_api::{
    forgejo::session_link::task_link,
    json::{self, Object, Value},
};
fn task() -> Object {
    let Value::Object(task)=json::parse(r#"{"id":"task/one","completed_at":"2026-01-01T00:00:00Z","created_at":"2025-01-01T00:00:00Z","metadata":{}}"#).unwrap() else {panic!()};
    task
}
#[test]
fn fallback_signature_matches_python_and_is_stable() {
    let task = task();
    let expected = "https://api.example/sessions/tasks/task%2Fone?expires=1767225900&signature=b7b11b723ba2d3b758829d1e2c486682758b8eb6cf760895eb33eda0df18aa42";
    for _ in 0..2 {
        assert_eq!(
            task_link(
                &task,
                Some("https://api.example/"),
                Some("test-session-secret"),
                300
            )
            .as_deref(),
            Some(expected)
        );
    }
    let mut other = task.clone();
    other.insert("id".into(), Value::String("task/two".into()));
    assert_ne!(
        task_link(
            &other,
            Some("https://api.example"),
            Some("test-session-secret"),
            300
        ),
        Some(expected.into())
    );
}
#[test]
fn native_link_takes_precedence_but_unsafe_urls_never_render() {
    let mut task = task();
    let native = "https://forgejo.example/owner/repo/agent/tasks/42";
    task.insert(
        "metadata".into(),
        Value::Object(Object::from([(
            "forgejo_agent_task_url".into(),
            Value::String(native.into()),
        )])),
    );
    assert_eq!(task_link(&task, None, None, 0), Some(native.into()));
    for bad in [
        "javascript:alert(1)",
        "https://user:secret@forgejo.example/task",
        "https://forgejo.example/task)evil",
        "https://forgejo.example/task\nsecret",
    ] {
        task.insert(
            "metadata".into(),
            Value::Object(Object::from([(
                "forgejo_agent_task_url".into(),
                Value::String(bad.into()),
            )])),
        );
        assert_eq!(task_link(&task, None, None, 300), None);
    }
}
#[test]
fn absent_or_invalid_fallback_configuration_omits_link() {
    for origin in [
        None,
        Some("https://api.example/path"),
        Some("https://api.example\nheader: value"),
    ] {
        assert_eq!(task_link(&task(), origin, Some("secret"), 300), None);
    }
    assert_eq!(
        task_link(&task(), Some("https://api.example"), None, 300),
        None
    );
    assert_eq!(
        task_link(&task(), Some("https://api.example"), Some("secret"), 0),
        None
    );
    let mut task = task();
    task.insert("completed_at".into(), Value::Null);
    assert!(
        task_link(&task, Some("https://api.example"), Some("secret"), 300)
            .unwrap()
            .contains("expires=1735689900")
    );
}
