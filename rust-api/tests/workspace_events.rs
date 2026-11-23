use codetether_api::{
    http::events::Event,
    json::{self, Value},
    workspace_events,
};

fn decode(event: Event) -> (String, Value) {
    let wire = std::str::from_utf8(event.as_bytes()).unwrap();
    let (name, data) = wire.trim_end_matches('\n').split_once("\ndata: ").unwrap();
    (
        name.strip_prefix("event: ").unwrap().into(),
        json::parse(data).unwrap(),
    )
}

#[test]
fn preserves_frozen_python_dashboard_event_contract() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/workspace_events.json")).unwrap()
    else {
        panic!()
    };
    assert_eq!(cases.len(), 30);
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        if case["kind"] == Value::String("agent".into()) {
            let Value::Object(input) = &case["input"] else {
                panic!()
            };
            let (name, data) = decode(workspace_events::agent(input, "workspace").unwrap());
            assert!(data == case["expected"], "case {index}");
            let Value::Object(data) = data else { panic!() };
            assert!(data["event_type"] == Value::String(name));
        } else {
            let Value::String(input) = &case["input"] else {
                panic!()
            };
            let actual =
                workspace_events::output(input, "task", Some("worker"), Some("session")).unwrap();
            match &case["expected"] {
                Value::Null => assert!(actual.is_none(), "case {index}"),
                Value::Object(expected) => {
                    let (name, data) = decode(actual.unwrap());
                    assert!(expected["event"] == Value::String(name), "case {index}");
                    assert!(expected["data"] == data, "case {index}");
                }
                _ => panic!(),
            }
        }
    }
}

#[test]
fn bounds_frames_and_rejects_event_header_injection() {
    use codetether_api::http::events::EventError;
    assert!(matches!(
        workspace_events::output(&"x".repeat(2 * 1024 * 1024 + 1), "t", None, None),
        Err(EventError::TooLarge)
    ));
    assert!(matches!(
        workspace_events::output(r#"{"type":"bad\nid: forged"}"#, "t", None, None),
        Err(EventError::InvalidField)
    ));
    assert!(workspace_events::output("[]", "t", None, None).is_err());
    let Value::Object(input) = json::parse(r#"{"type":"bad\nid: forged"}"#).unwrap() else {
        panic!()
    };
    assert!(matches!(
        workspace_events::agent(&input, "w"),
        Err(EventError::InvalidField)
    ));
    let (_, value) = decode(
        workspace_events::output("hello", "t", None, None)
            .unwrap()
            .unwrap(),
    );
    let Value::Object(value) = value else {
        panic!()
    };
    assert!(value["worker_id"] == Value::Null && value["session_id"] == Value::Null);
}
