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
#[test]
fn task_and_stream_roundtrip_current_wire_shapes() {
    for input in [
        r#"{"task":{"id":"t","contextId":"c","status":{"state":"TASK_STATE_WORKING"},"history":[{"messageId":"m","role":"ROLE_USER","parts":[{"text":"run"}]}]}}"#,
        r#"{"message":{"messageId":"m","contextId":"c","role":"ROLE_AGENT","parts":[{"text":"hello"}]}}"#,
        r#"{"statusUpdate":{"taskId":"t","contextId":"c","status":{"state":"TASK_STATE_INPUT_REQUIRED"},"metadata":{"reason":"approval"}}}"#,
        r#"{"artifactUpdate":{"taskId":"t","contextId":"c","artifact":{"artifactId":"a","parts":[{"text":"chunk"}]},"append":true,"lastChunk":true}}"#,
    ] {
        let input = value(input);
        assert_eq!(
            StreamResponse::from_value(&input).unwrap().to_value(),
            input
        );
    }
    for input in [
        r#"{}"#,
        r#"{"task":null}"#,
        r#"{"task":{},"message":{}}"#,
        r#"{"statusUpdate":{"taskId":"t","status":{"state":"TASK_STATE_COMPLETED"}}}"#,
        r#"{"task":{"id":"t","status":{"state":"completed"}}}"#,
        r#"{"task":{"id":"t"}}"#,
    ] {
        assert!(
            StreamResponse::from_value(&value(input)).is_err(),
            "{input}"
        );
    }
}
#[test]
fn protobuf_timestamps_preserve_nanoseconds_and_normalize_utc() {
    use crate::timestamp::ProtoTimestamp;
    for (input, expected) in [
        (
            "2026-11-22T01:02:03.123456789+01:00",
            "2026-11-22T00:02:03.123456789Z",
        ),
        ("2024-03-01T00:30:00+01:00", "2024-02-29T23:30:00Z"),
        ("2026-11-22T00:00:00.1Z", "2026-11-22T00:00:00.100Z"),
        ("2026-11-22T00:00:00.000001Z", "2026-11-22T00:00:00.000001Z"),
        ("0001-01-01T00:00:00Z", "0001-01-01T00:00:00Z"),
    ] {
        assert_eq!(ProtoTimestamp::parse(input).unwrap().as_str(), expected);
    }
    for input in [
        "2026-11-22",
        "2026-11-22T00:00:00",
        "2026-11-22T00:00:00.1234567890Z",
        "2026-02-29T00:00:00Z",
        "2026-11-22T00:00:00+0000",
        "0001-01-01T00:00:00+01:00",
        "9999-12-31T23:59:59-01:00",
        "2026-11-22T00:00:60Z",
        "☃",
    ] {
        assert!(ProtoTimestamp::parse(input).is_err(), "{input}");
    }
    let input = value(
        r#"{"state":"TASK_STATE_COMPLETED","timestamp":"2026-11-22T01:00:00.123456789+01:00"}"#,
    );
    let Value::Object(output) = TaskStatus::from_value(&input).unwrap().to_value() else {
        panic!()
    };
    assert_eq!(
        output["timestamp"],
        Value::String("2026-11-22T00:00:00.123456789Z".into())
    );
}
#[test]
fn send_configuration_preserves_explicit_zero_and_push_credentials() {
    let input = value(
        r#"{"tenant":"t","message":{"messageId":"m","role":"ROLE_USER","parts":[{"text":"run"}]},"configuration":{"historyLength":0,"returnImmediately":true,"acceptedOutputModes":["text/plain"],"taskPushNotificationConfig":{"url":"https://example.test/callback","token":"test-token","authentication":{"scheme":"Bearer","credentials":"test-only"}}}}"#,
    );
    assert_eq!(
        SendMessageRequest::from_value(&input).unwrap().to_value(),
        input
    );
    let absent = SendConfiguration::from_value(&value("{}")).unwrap();
    assert_eq!(absent.history_length, None);
    assert!(!absent.return_immediately);
    for input in [
        r#"{"returnImmediately":"true"}"#,
        r#"{"blocking":true}"#,
        r#"{"taskPushNotificationConfig":{"authentication":{"scheme":"Bearer"}}}"#,
    ] {
        assert!(SendConfiguration::from_value(&value(input)).is_err());
    }
}
#[test]
fn history_limits_are_exact_nonnegative_int32_values() {
    for (input, expected) in [
        ("0", 0),
        ("2147483647", 2147483647),
        ("1e2", 100),
        ("100e-2", 1),
        ("1.00", 1),
        ("-0", 0),
    ] {
        for limit in [value(input), Value::String(input.into())] {
            let request = Value::Object(Object::from([
                ("id".into(), Value::String("t".into())),
                ("historyLength".into(), limit),
            ]));
            assert_eq!(
                GetTaskRequest::from_value(&request).unwrap().history_length,
                Some(expected)
            );
        }
    }
    for input in [
        "-1",
        "2147483648",
        "1.00000000000000001",
        "1e-100",
        "true",
        "[]",
        "1e100",
    ] {
        let request = value(&format!(r#"{{"id":"t","historyLength":{input}}}"#));
        assert!(GetTaskRequest::from_value(&request).is_err(), "{input}");
    }
}
#[test]
fn current_interface_rejects_legacy_and_ambiguous_versions() {
    use version::{VersionError, require_current};
    assert_eq!(require_current(&["1.0"]), Ok(()));
    assert_eq!(require_current(&["1.0.9"]), Ok(()));
    assert_eq!(require_current(&[]), Err(VersionError::Unsupported));
    assert_eq!(require_current(&[""]), Err(VersionError::Unsupported));
    assert_eq!(require_current(&["0.3"]), Err(VersionError::Unsupported));
    assert_eq!(require_current(&["2.0"]), Err(VersionError::Unsupported));
    assert_eq!(require_current(&["1.0", "0.3"]), Err(VersionError::Invalid));
    assert_eq!(require_current(&["1.0,0.3"]), Err(VersionError::Invalid));
}
#[test]
fn stored_projection_preserves_content_without_old_wire_fields() {
    use crate::{protocol::models as stored, timestamp::Timestamp};
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00".into())).unwrap();
    let record = stored::Task::from_value_at(&value(r#"{"id":"t","contextId":"c","status":"pending","worker_id":"internal-worker","artifacts":[{"artifactId":"a","parts":[{"kind":"file","file":{"bytes":"aGk=","mimeType":"text/plain","name":"hello.txt"}}]}],"history":[{"messageId":"m","role":"user","parts":[{"kind":"text","text":"run"}]}]}"#), &now).unwrap();
    let current = Task::try_from(&record).unwrap();
    assert_eq!(current.status.state, TaskState::Submitted);
    assert_eq!(
        current.status.timestamp.unwrap().as_str(),
        "2026-11-22T12:00:00Z"
    );
    let output = current.artifacts[0].parts[0].to_value();
    assert_eq!(
        output,
        value(r#"{"raw":"aGk=","mediaType":"text/plain","filename":"hello.txt"}"#)
    );
    let mut bad = record.clone();
    bad.history[0].message_id.clear();
    assert!(Task::try_from(&bad).is_err());
    let mut bad = record;
    bad.artifacts[0].parts[0].file.as_mut().unwrap().uri = Some("https://example.test/file".into());
    assert!(Task::try_from(&bad).is_err());
}
#[test]
fn listing_uses_timestamp_cursor_with_stable_ties_and_bound_filters() {
    let task = |id: &str, time: &str| {
        Task::from_value(&value(&format!(r#"{{"id":"{id}","contextId":"c","status":{{"state":"TASK_STATE_COMPLETED","timestamp":"{time}"}}}}"#))).unwrap()
    };
    let tasks = vec![
        task("older", "2026-11-22T00:00:00Z"),
        task("b", "2026-11-22T00:00:00.001Z"),
        task("a", "2026-11-22T00:00:00.001Z"),
    ];
    let mut request =
        ListTasksRequest::from_value(&value(r#"{"pageSize":1,"contextId":"c"}"#)).unwrap();
    let first = list_page::page(tasks.clone(), &request).unwrap();
    assert_eq!(first.tasks[0].id, "a");
    assert_eq!(first.total_size, 3);
    request.page_token = Some(first.next_page_token);
    let second = list_page::page(tasks.clone(), &request).unwrap();
    assert_eq!(second.tasks[0].id, "b");
    request.page_token = Some(second.next_page_token);
    let third = list_page::page(tasks.clone(), &request).unwrap();
    assert_eq!(third.tasks[0].id, "older");
    assert!(third.next_page_token.is_empty());
    request.context_id = Some("different".into());
    assert!(list_page::page(tasks, &request).is_err());
    for input in [
        r#"{"pageSize":0}"#,
        r#"{"pageSize":101}"#,
        r#"{"historyLength":-1}"#,
        r#"{"includeArtifacts":1}"#,
    ] {
        assert!(ListTasksRequest::from_value(&value(input)).is_err());
    }
}
