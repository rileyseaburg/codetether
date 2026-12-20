//! Real unit checks; example: filter tests by `postgres::boards::tests` after wiring.
use super::{auth::{is_uuid, parse_json_object}, routes::{BoardRoute, parse_route}};
use crate::{http::Request, postgres::execution_claim::Error};

#[test]
fn board_routes() {
    assert_eq!(parse_route("/v1/boards"), Some(BoardRoute::Collection));
    assert_eq!(parse_route("/v1/boards/ENG"), Some(BoardRoute::Detail("ENG".into())));
    assert_eq!(parse_route("/v1/boards/ENG/columns"), Some(BoardRoute::Columns("ENG".into())));
    let id = "01234567-89ab-cdef-0123-456789abcdef";
    assert_eq!(parse_route(&format!("/v1/boards/{id}")), Some(BoardRoute::Detail(id.into())));
    for path in ["/v1/boards/ENG/tickets", "/v1/boards/ENG/tickets/1", "/v1/boards/ENG/events",
        "/v1/boards/", "/v1/boards//columns", "/v1/boards/ENG/columns/more", "/v1/boardsX",
        "/v1/boards/ENG/", "/v1/boards/ENG?x=1", "/v1/boards/%2f"] {
        assert_eq!(parse_route(path), None, "{path}");
    }
}
#[test]
fn canonical_uuid_syntax() {
    for id in ["01234567-89ab-cdef-0123-456789abcdef", "ABCDEF01-2345-6789-ABCD-EF0123456789"] {
        assert!(is_uuid(id));
    }
    for id in ["", "ENG", "0123456789abcdef0123456789abcdef", "01234567_89ab-cdef-0123-456789abcdef",
        "g1234567-89ab-cdef-0123-456789abcdef", "01234567-89ab-cdef-0123-456789abcde", "é123456-89ab-cdef-0123-456789abcdef"] {
        assert!(!is_uuid(id), "{id}");
    }
}
#[test]
fn json_requires_media_type_and_bounded_body() {
    let mut request = Request { method: "POST".into(), target: "/v1/boards".into(),
        headers: vec![], trailers: vec![], body: b"{}".to_vec() };
    assert_eq!(parse_json_object(&request, 2), Err(Error::Invalid));
    request.headers.push(crate::http::Header { name: "Content-Type".into(), value: b"application/json".to_vec() });
    assert_eq!(parse_json_object(&request, 1), Err(Error::Invalid));
    assert!(parse_json_object(&request, 2).unwrap().is_empty());
    request.body = b"{\"name\":\"Engineering\"}".to_vec();
    assert!(parse_json_object(&request, 1024).unwrap().contains_key("name"));
    request.headers[0].value = b"Application/JSON; charset=utf-8".to_vec();
    assert!(parse_json_object(&request, 1024).is_ok());
    for body in [b"[]".as_slice(), b"null", b"{", b"\xff", b"{\"x\":1,\"x\":2}"] {
        request.body = body.to_vec();
        assert_eq!(parse_json_object(&request, 1024), Err(Error::Invalid));
    }
    request.body = b"{}".to_vec();
    for media in ["text/plain", "application/jsonp", ""] {
        request.headers[0].value = media.as_bytes().to_vec();
        assert_eq!(parse_json_object(&request, 1024), Err(Error::Invalid));
    }
    request.headers[0].value = b"application/json".to_vec();
    request.headers.push(request.headers[0].clone());
    assert_eq!(parse_json_object(&request, 1024), Err(Error::Invalid));
}
#[test]
fn enabled_environment_spellings() {
    for (value, expected) in [(None, false), (Some("1"), true), (Some(" true "), true),
        (Some("YES"), true), (Some("\tOn\n"), true), (Some(""), false), (Some("0"), false),
        (Some("false"), false), (Some("truthy"), false), (Some("1x"), false)] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "postgres::boards::tests::enabled_child", "--nocapture"])
            .env("BRD04_FLAG_EXPECTED", if expected { "true" } else { "false" })
            .env_remove("CODETETHER_BOARDS_ENABLED");
        if let Some(value) = value { child.env("CODETETHER_BOARDS_ENABLED", value); }
        assert!(child.status().unwrap().success(), "{value:?}");
    }
}
#[test]
fn enabled_child() {
    if let Ok(expected) = std::env::var("BRD04_FLAG_EXPECTED") {
        assert_eq!(super::enabled(), expected == "true");
    }
}