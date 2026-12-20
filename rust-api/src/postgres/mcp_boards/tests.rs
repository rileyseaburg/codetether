//! Real schema, routing and response tests; no I/O or mocks.
use super::*;
use crate::http::Response;
fn object(s: &str) -> Object {
    let Value::Object(o) = json::parse(s).unwrap() else { panic!("object required") }; o
}
#[test]
fn catalog_is_exact_and_closed() {
    let tools = definitions(); assert_eq!(tools.len(), 13);
    let mut names = std::collections::BTreeSet::new();
    for tool in tools {
        assert_eq!(json::parse(&json::encode(&tool)).unwrap(), tool);
        let Value::Object(t) = tool else { panic!("tool") };
        let Value::String(name) = &t["name"] else { panic!("name") };
        assert!(handles(name)); assert!(names.insert(name.clone()));
        let Value::Object(s) = &t["inputSchema"] else { panic!("schema") };
        assert_eq!(s["additionalProperties"], Value::Bool(false));
        assert_eq!(s["type"], Value::String("object".into()));
        let Value::Object(properties) = &s["properties"] else { panic!("properties") };
        let Value::Array(required) = &s["required"] else { panic!("required") };
        for key in required { let Value::String(k) = key else { panic!("key") }; assert!(properties.contains_key(k)); }
    }
    assert!(TOOL_NAMES.iter().all(|n| names.contains(*n))); assert!(!handles("unknown"));
}
#[test]
fn all_routes_use_real_handlers_and_strip_selectors() {
    for (name, args, method, path, owner) in [
        ("board_list", r#"{"include_archived":true}"#, "GET", "/v1/boards?include_archived=true", 0),
        ("board_get", r#"{"board":"ENG"}"#, "GET", "/v1/boards/ENG", 0),
        ("ticket_list", r#"{"board":"ENG","label":"a&b","limit":2}"#, "GET", "/v1/boards/ENG/tickets?label=a%26b&limit=2", 1),
        ("ticket_get", r#"{"ticket":"ENG-1"}"#, "GET", "/v1/tickets/ENG-1", 1),
        ("ticket_create", r#"{"board":"ENG","title":"Fix"}"#, "POST", "/v1/boards/ENG/tickets", 1),
        ("ticket_update", r#"{"ticket":"ENG-1","version":1,"title":"Fixed"}"#, "PATCH", "/v1/tickets/ENG-1", 1),
        ("ticket_transition", r#"{"ticket":"ENG-1","to_column":"ready"}"#, "POST", "/v1/tickets/ENG-1/transition", 1),
        ("ticket_comment", r#"{"ticket":"ENG-1","body":"Reviewed"}"#, "POST", "/v1/tickets/ENG-1/comments", 1),
        ("ticket_link_forgejo", r#"{"ticket":"ENG-1","repository":"owner/repo","link_type":"issue"}"#, "POST", "/v1/tickets/ENG-1/forgejo-links", 3),
        ("ticket_claim", r#"{"ticket":"ENG-1","worker_id":"w"}"#, "POST", "/v1/tickets/ENG-1/claim", 2),
        ("ticket_claim", r#"{"board":"ENG","worker_id":"w"}"#, "POST", "/v1/boards/ENG/tickets/claim-next", 2),
        ("ticket_heartbeat", r#"{"ticket":"ENG-1","worker_id":"w","claim_epoch":1}"#, "POST", "/v1/tickets/ENG-1/heartbeat", 2),
        ("ticket_handoff", r#"{"ticket":"ENG-1","claim_epoch":1,"to_category":"ready","summary":"Done"}"#, "POST", "/v1/tickets/ENG-1/handoff", 2),
        ("ticket_release", r#"{"ticket":"ENG-1","claim_epoch":1,"to_category":"ready"}"#, "POST", "/v1/tickets/ENG-1/release", 2),
    ] {
        let r = dispatch::request(name, &object(args)).unwrap();
        assert_eq!(r.method, method); assert_eq!(r.target, path);
        let owners = [boards::http::recognizes(r.path()), tickets::http::recognizes(r.path()), ticket_claim::http::recognizes(r.path()), ticket_forgejo::http::recognizes(r.path())];
        assert!(owners[owner]); assert_eq!(owners.iter().filter(|v| **v).count(), 1);
        if method == "GET" { assert!(r.body.is_empty()); assert!(r.headers.is_empty()); }
        else {
            assert_eq!(r.header_values("content-type").next(), Some(b"application/json".as_slice()));
            let b = object(std::str::from_utf8(&r.body).unwrap()); let mut expected = object(args);
            expected.remove("board"); expected.remove("ticket"); assert_eq!(b, expected);
        }
    }
    assert_eq!(dispatch::request("board_get", &object(r#"{"board":"ENG ?"}"#)).unwrap().target, "/v1/boards/ENG%20%3F");
}
#[test]
fn rejects_spoofing_ambiguity_and_invalid_schema_values() {
    for key in ["tenant_id", "created_by_id", "created_by_type", "actor_type", "user_id"] {
        let mut a = object(r#"{"board":"ENG"}"#); a.insert(key.into(), Value::String("spoof".into()));
        assert!(matches!(dispatch::request("board_get", &a), Err(HandlerError::InvalidParams)));
    }
    for (name, args) in [("ticket_claim", r#"{"worker_id":"w"}"#), ("ticket_claim", r#"{"worker_id":"w","ticket":"T-1","board":"T"}"#), ("board_get", "{}"), ("board_list", r#"{"include_archived":"true"}"#), ("board_list", r#"{"extra":1}"#), ("ticket_list", r#"{"board":"ENG","limit":1.5}"#), ("board_get", r#"{"board":"a/b"}"#)] {
        assert!(matches!(dispatch::request(name, &object(args)), Err(HandlerError::InvalidParams)));
    }
    assert!(matches!(dispatch::request("unknown", &Object::new()), Err(HandlerError::Unsupported)));
}
#[test]
fn maps_http_status_and_preserves_collections() {
    for (status, expected) in [(401, HandlerError::Unauthorized), (403, HandlerError::Forbidden), (400, HandlerError::InvalidParams), (422, HandlerError::InvalidParams), (500, HandlerError::Unavailable)] {
        assert_eq!(dispatch::response(Response { status, headers: vec![], body: vec![] }, "ticket_get"), Err(expected));
    }
    for (status, body, key) in [(200, "[]", "tickets"), (201, r#"{"id":"T-1"}"#, "id"), (204, "", "claimed"), (404, "not JSON", "error"), (409, r#"{"error":"conflict"}"#, "error")] {
        let r = dispatch::response(Response { status, headers: vec![], body: body.as_bytes().to_vec() }, "ticket_list").unwrap();
        assert_eq!(r["isError"], Value::Bool(matches!(status, 404 | 409)));
        let Value::Object(b) = &r["structuredContent"] else { panic!("object") }; assert!(b.contains_key(key));
        if status == 204 { assert_eq!(b[key], Value::Bool(false)); }
    }
}