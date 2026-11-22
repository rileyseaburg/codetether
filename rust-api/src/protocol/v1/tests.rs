use super::*;
use crate::json;
fn value(input: &str) -> Value {
    json::parse(input).unwrap()
}
#[test]
fn current_message_preserves_context_references_and_all_content_forms() {
    let input = value(
        r#"{"messageId":"m1","role":"ROLE_USER","contextId":"c1","taskId":"t1","referenceTaskIds":["t0"],"extensions":["https://example.test/ext"],"metadata":{"trace":"x"},"parts":[{"text":"hello","mediaType":"text/plain"},{"raw":"aGk=","filename":"greeting.txt"},{"url":"https://example.test/file"},{"data":null},{"data":{"x":[1,true]}}]}"#,
    );
    let message = Message::from_value(&input).unwrap();
    assert_eq!(message.to_value(), input);
    assert_eq!(message.context_id.as_deref(), Some("c1"));
    assert!(matches!(
        message.parts[3].content,
        Content::Data(Value::Null)
    ));
}
#[test]
fn content_union_and_legacy_shapes_are_rejected() {
    for input in [
        r#"{}"#,
        r#"{"text":null}"#,
        r#"{"text":"x","data":null}"#,
        r#"{"url":"x","raw":"eA=="}"#,
        r#"{"text":1}"#,
        r#"{"kind":"text","text":"x"}"#,
        r#"{"file":{"uri":"x"}}"#,
        r#"{"text":"x","metadata":[]}"#,
    ] {
        assert!(Part::from_value(&value(input)).is_err(), "{input}");
    }
}
#[test]
fn raw_bytes_follow_protojson_base64_forms() {
    for raw in ["", "aGk=", "aGk", "eA==", "eA", "-_8=", "+/8="] {
        let row = Value::Object(Object::from([("raw".into(), Value::String(raw.into()))]));
        let output = Part::from_value(&row).unwrap().to_value();
        assert_eq!(Part::from_value(&output).unwrap().to_value(), output);
    }
    for raw in ["x", "eA=", "eA===", "aG=k", "aG k", "☃", "===="] {
        let row = Value::Object(Object::from([("raw".into(), Value::String(raw.into()))]));
        assert!(Part::from_value(&row).is_err(), "{raw}");
    }
}
#[test]
fn required_fields_and_version_specific_roles_are_checked() {
    for input in [
        r#"{"role":"ROLE_USER","parts":[]}"#,
        r#"{"messageId":"","role":"ROLE_USER","parts":[]}"#,
        r#"{"messageId":"m","role":"user","parts":[]}"#,
        r#"{"messageId":"m","role":"ROLE_UNSPECIFIED","parts":[]}"#,
        r#"{"messageId":"m","role":"ROLE_USER"}"#,
        r#"{"messageId":"m","role":"ROLE_USER","parts":[],"referenceTaskIds":[3]}"#,
    ] {
        assert!(Message::from_value(&value(input)).is_err(), "{input}");
    }
    let parsed = Message::from_value(&value(r#"{"messageId":"m","role":2,"parts":[]}"#)).unwrap();
    assert_eq!(parsed.role, Role::Agent);
    let Value::Object(out) = parsed.to_value() else {
        panic!()
    };
    assert_eq!(out["role"], Value::String("ROLE_AGENT".into()));
    assert!(!out.contains_key("kind"));
}
#[test]
fn proto_field_aliases_normalize_and_duplicates_fail() {
    let input = value(
        r#"{"message_id":"m","role":"ROLE_USER","context_id":"c","reference_task_ids":["t"],"parts":[{"raw":"-_8","media_type":"application/octet-stream"}]}"#,
    );
    let output = Message::from_value(&input).unwrap().to_value();
    assert_eq!(
        output,
        value(
            r#"{"messageId":"m","role":"ROLE_USER","contextId":"c","referenceTaskIds":["t"],"parts":[{"raw":"+/8=","mediaType":"application/octet-stream"}]}"#
        )
    );
    for input in [
        r#"{"message_id":"m","messageId":"n","role":"ROLE_USER","parts":[]}"#,
        r#"{"messageId":"m","role":"ROLE_USER","parts":[],"unexpected":true}"#,
    ] {
        assert!(Message::from_value(&value(input)).is_err());
    }
}
#[test]
fn artifact_retains_output_metadata_and_requires_content() {
    let input = value(
        r#"{"artifactId":"a1","name":"result","description":"output","parts":[{"data":{"answer":42}}],"metadata":{"revision":1},"extensions":["https://example.test/ext"]}"#,
    );
    assert_eq!(Artifact::from_value(&input).unwrap().to_value(), input);
    for input in [
        r#"{"artifactId":"a","parts":[]}"#,
        r#"{"artifactId":"a"}"#,
        r#"{"parts":[{"text":"x"}]}"#,
        r#"{"artifactId":"a","parts":[{"kind":"text","text":"x"}]}"#,
    ] {
        assert!(Artifact::from_value(&value(input)).is_err());
    }
    let alias = value(r#"{"artifact_id":"a","parts":[{"text":"x"}]}"#);
    assert_eq!(Artifact::from_value(&alias).unwrap().artifact_id, "a");
}
#[test]
fn task_states_distinguish_interruption_from_terminal_results() {
    let cases = [
        (TaskState::Submitted, false, false),
        (TaskState::Working, false, false),
        (TaskState::Completed, true, false),
        (TaskState::Failed, true, false),
        (TaskState::Canceled, true, false),
        (TaskState::InputRequired, false, true),
        (TaskState::Rejected, true, false),
        (TaskState::AuthRequired, false, true),
    ];
    for (index, (state, terminal, interrupted)) in cases.into_iter().enumerate() {
        assert_eq!(
            TaskState::from_value(&Value::from((index + 1) as u64)).unwrap(),
            state
        );
        assert_eq!(TaskState::from_value(&state.to_value()).unwrap(), state);
        assert_eq!(state.is_terminal(), terminal);
        assert_eq!(state.is_interrupted(), interrupted);
    }
    for input in [
        "0",
        "9",
        "null",
        "true",
        "\"completed\"",
        "\"TASK_STATE_UNSPECIFIED\"",
    ] {
        assert!(TaskState::from_value(&value(input)).is_err());
    }
}
