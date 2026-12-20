//! Real route regression tests; example: `parse_events_route("/v1/boards/ENG/events")`.
use super::{parse_events_route, recognizes};

#[test]
fn accepts_board_key_and_uuid() {
    for id in ["ENG", "01234567-89ab-cdef-0123-456789abcdef"] {
        let path = format!("/v1/boards/{id}/events");
        assert_eq!(parse_events_route(&path), Some(id.into()));
        assert!(recognizes(&path));
    }
}

#[test]
fn rejects_other_routes_and_empty_or_nested_segments() {
    for path in ["/v1/boards/ENG", "/v1/boards/ENG/tickets", "/v1/boards//events",
        "/v1/boards/ENG/child/events", "/v1/boards/ENG/events/",
        "/v1/boards/ENG/events?after=1", "/v2/boards/ENG/events", ""] {
        assert_eq!(parse_events_route(path), None, "{path:?}");
        assert!(!recognizes(path), "{path:?}");
    }
}

#[test]
fn rejects_ascii_and_unicode_control_characters() {
    for ch in (0..=0x9f).filter_map(char::from_u32).filter(|ch| ch.is_control()) {
        let path = format!("/v1/boards/EN{ch}G/events");
        assert_eq!(parse_events_route(&path), None, "{path:?}");
        assert!(!recognizes(&path), "{path:?}");
    }
}

#[test]
fn payload_keeps_only_validated_metadata() {
    use crate::json::{Object, Value};
    let safe = Object::from([
        ("id".into(), Value::String("01234567-89ab-cdef-0123-456789abcdef".into())),
        ("comment_kind".into(), Value::String("handoff".into())),
    ]);
    let mut input = safe.clone();
    for key in ["text", "access_key", "prompt", "credentials", "description", "title"] {
        input.insert(key.into(), Value::String("must not be published".into()));
    }
    input.insert("payload".into(), Value::Object(input.clone()));
    assert_eq!(super::replay::scrub(&Value::Object(input)), Value::Object(safe));
}

#[test]
fn payload_rejects_scalars_arrays_and_unvalidated_metadata() {
    use crate::json::{Object, Value};
    let empty = Value::Object(Object::new());
    for input in [Value::Null, Value::String("raw prompt".into()),
        Value::Array(vec![Value::String("credential".into())])] {
        assert_eq!(super::replay::scrub(&input), empty);
    }
    let invalid = Object::from([
        ("id".into(), Value::String("not a uuid".into())),
        ("version".into(), Value::String("secret".into())),
        ("comment_kind".into(), Value::String("raw prompt".into())),
        ("ticket_type".into(), Value::Object(Object::new())),
    ]);
    assert_eq!(super::replay::scrub(&Value::Object(invalid)), empty);
}