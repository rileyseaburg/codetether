//! Pure route and payload regression tests; no mocks or database writes.
use super::{routes::{parse_route, ClaimRoute as R}, *};
fn body(raw: &str) -> Object { let Value::Object(b) = json::parse(raw).unwrap() else { panic!("object") }; b }
#[test]
fn exact_routes() {
    for (path, route) in [("/v1/boards/ENG/tickets/claim-next", R::ClaimNext("ENG".into())),
        ("/v1/tickets/ENG-1/claim", R::Claim("ENG-1".into())),
        ("/v1/tickets/ENG-1/heartbeat", R::Heartbeat("ENG-1".into())),
        ("/v1/tickets/ENG-1/release", R::Release("ENG-1".into())),
        ("/v1/tickets/ENG-1/handoff", R::Handoff("ENG-1".into()))] {
        assert_eq!(parse_route(path), Some(route)); assert!(http::recognizes(path));
    }
}
#[test]
fn reject_non_claim_and_unsafe_routes() {
    for path in ["/v1/tickets/ENG-1", "/v1/boards/ENG/tickets", "/v1/tickets//claim",
        "/v1/tickets/../claim", "/v1/tickets/ENG%2f1/claim", "/v1/tickets/ENG-1/claim/",
        "/v1/tickets/ENG-1/claim?x=1", "/v1/tickets/ENG-1/claim-next", "/v1/boards//tickets/claim-next"] {
        assert_eq!(parse_route(path), None); assert!(!http::recognizes(path));
    }
    assert!(parse_route(&format!("/v1/tickets/{}/claim", "x".repeat(1025))).is_none());
}
#[test]
fn claim_payload_defaults_and_boundaries() {
    assert!(validate(&body(r#"{"worker_id":"w"}"#), "claim").is_ok());
    for seconds in [60, 86400] { assert!(validate(&body(&format!(r#"{{"worker_id":"w","lease_seconds":{seconds}}}"#)), "claim").is_ok()); }
    for role in ["triage", "prepare", "implement", "review", "fix", "remediate", "verify"] {
        assert!(validate(&body(&format!(r#"{{"worker_id":"w","role":"{role}","capabilities":["a"],"models_supported":[]}}"#)), "claim").is_ok());
    }
    for n in [256, 257] { assert_eq!(validate(&body(&format!(r#"{{"worker_id":"{}"}}"#, "w".repeat(n))), "claim").is_ok(), n == 256); }
}
#[test]
fn invalid_claim_payloads() {
    for raw in [r#"{}"#, r#"{"worker_id":""}"#, r#"{"worker_id":" "}"#,
        r#"{"worker_id":1}"#, r#"{"worker_id":"w","unknown":1}"#, r#"{"worker_id":"w","role":"owner"}"#,
        r#"{"worker_id":"w","lease_seconds":59}"#, r#"{"worker_id":"w","lease_seconds":86401}"#,
        r#"{"worker_id":"w","lease_seconds":60.0}"#, r#"{"worker_id":"w","lease_seconds":"60"}"#,
        r#"{"worker_id":"w","capabilities":[1]}"#, r#"{"worker_id":"w","models_supported":null}"#,
        r#"{"worker_id":"w","agent_name":false}"#, r#"{"worker_id":"w\u0000"}"#] {
        assert_eq!(validate(&body(raw), "claim"), Err(Error::Invalid), "{raw}");
    }
}
#[test]
fn lease_and_handoff_payloads() {
    assert!(validate(&body(r#"{"worker_id":"w","claim_epoch":1}"#), "heartbeat").is_ok());
    for category in ["ready", "blocked"] { assert!(validate(&body(&format!(r#"{{"claim_epoch":1,"to_category":"{category}","reason":"retry"}}"#)), "release").is_ok()); }
    for category in ["ready", "in_review", "changes_requested"] {
        assert!(validate(&body(&format!(r#"{{"claim_epoch":1,"to_category":"{category}","summary":"done","target_agent_name":"reviewer","required_capabilities":["rust"],"preferred_session_id":"s"}}"#)), "handoff").is_ok());
    }
    for n in [0, 1, 8000, 8001] {
        assert_eq!(validate(&body(&format!(r#"{{"claim_epoch":1,"to_category":"ready","summary":"{}"}}"#, "é".repeat(n))), "handoff").is_ok(), (1..=8000).contains(&n));
    }
}
#[test]
fn reject_invalid_lease_payloads() {
    for raw in [r#"{"claim_epoch":0,"to_category":"ready"}"#, r#"{"claim_epoch":-1,"to_category":"ready"}"#,
        r#"{"claim_epoch":1.0,"to_category":"ready"}"#, r#"{"claim_epoch":"1","to_category":"ready"}"#,
        r#"{"claim_epoch":9223372036854775808,"to_category":"ready"}"#, r#"{"claim_epoch":1,"to_category":"done"}"#,
        r#"{"claim_epoch":1,"to_category":"ready","extra":true}"#] { assert_eq!(validate(&body(raw), "release"), Err(Error::Invalid)); }
    for raw in [r#"{"claim_epoch":1}"#, r#"{"claim_epoch":1,"worker_id":"w","lease_seconds":null}"#] {
        assert_eq!(validate(&body(raw), "heartbeat"), Err(Error::Invalid));
    }
    for raw in [r#"{"claim_epoch":1,"to_category":"blocked","summary":"x"}"#,
        r#"{"claim_epoch":1,"to_category":"ready","summary":"x","required_capabilities":[false]}"#] {
        assert_eq!(validate(&body(raw), "handoff"), Err(Error::Invalid));
    }
}