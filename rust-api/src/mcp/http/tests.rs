use super::*;
use crate::{
    http::Header,
    json::{self, Object},
};

fn request(method: &str, name: Option<&str>) -> HttpRequest {
    let mut params = Object::from([(
        "_meta".into(),
        Value::Object(Object::from([
            (
                super::super::PROTOCOL_VERSION.into(),
                Value::String(super::super::VERSION.into()),
            ),
            (
                super::super::CLIENT_CAPABILITIES.into(),
                Value::Object(Object::new()),
            ),
        ])),
    )]);
    if let Some(name) = name {
        params.insert(
            if method == "resources/read" {
                "uri"
            } else {
                "name"
            }
            .into(),
            Value::String(name.into()),
        );
    }
    let body = json::encode(&Value::Object(Object::from([
        ("jsonrpc".into(), Value::String("2.0".into())),
        ("id".into(), Value::from(7_i64)),
        ("method".into(), Value::String(method.into())),
        ("params".into(), Value::Object(params)),
    ])))
    .into_bytes();
    HttpRequest {
        method: "POST".into(),
        target: "/mcp".into(),
        trailers: vec![],
        body,
        headers: vec![
            header("Content-Type", "application/json"),
            header("Accept", "application/json, text/event-stream"),
            header("MCP-Protocol-Version", super::super::VERSION),
            header("Mcp-Method", method),
        ],
    }
}
fn header(name: &str, value: &str) -> Header {
    Header {
        name: name.into(),
        value: value.as_bytes().to_vec(),
    }
}
fn error(request: &HttpRequest, origins: &[&str]) -> Response {
    match parse(request, origins) {
        Ok(_) => panic!("expected rejection"),
        Err(error) => error,
    }
}
fn assert_mismatch(request: &HttpRequest) {
    let response = error(request, &[]);
    assert_eq!(response.status, 400);
    let body = std::str::from_utf8(&response.body).unwrap();
    assert!(body.contains("-32020"));
    assert!(body.contains("\"id\":7"));
}

#[test]
fn origin_is_checked_before_body_and_method() {
    let mut call = request("server/discover", None);
    assert!(parse(&call, &[]).is_ok());
    call.headers
        .push(header("Origin", "https://dashboard.example"));
    assert!(parse(&call, &["https://dashboard.example"]).is_ok());
    assert_eq!(error(&call, &[]).status, 403);
    call.body = b"private malformed data".to_vec();
    let response = error(&call, &["https://other.example"]);
    assert_eq!(response.status, 403);
    assert!(
        !String::from_utf8(response.body)
            .unwrap()
            .contains("private")
    );
    call.headers
        .push(header("origin", "https://dashboard.example"));
    assert_eq!(error(&call, &["https://dashboard.example"]).status, 403);
}

#[test]
fn required_headers_are_single_and_match_case_sensitive_body_values() {
    for key in ["MCP-Protocol-Version", "Mcp-Method"] {
        let mut call = request("server/discover", None);
        call.headers.retain(|h| !h.name.eq_ignore_ascii_case(key));
        assert_mismatch(&call);
        call.headers.push(header(key, "wrong"));
        assert_mismatch(&call);
    }
    let mut call = request("server/discover", None);
    call.headers.push(header("mCp-MeThOd", "server/discover"));
    assert_mismatch(&call);
    call.headers.pop();
    call.headers
        .iter_mut()
        .for_each(|h| h.name.make_ascii_lowercase());
    assert!(parse(&call, &[]).is_ok());
}

#[test]
fn names_use_standard_utf8_base64_encoding_without_recursive_decode() {
    for (name, encoded) in [
        ("Hello, 世界", "SGVsbG8sIOS4lueVjA=="),
        (" padded ", "IHBhZGRlZCA="),
        ("line1\nline2", "bGluZTEKbGluZTI="),
        ("=?base64?literal?=", "PT9iYXNlNjQ/bGl0ZXJhbD89"),
    ] {
        for method in ["tools/call", "resources/read", "prompts/get"] {
            let mut call = request(method, Some(name));
            assert_mismatch(&call);
            call.headers
                .push(header("Mcp-Name", &format!("=?base64?{encoded}?=")));
            assert!(parse(&call, &[]).is_ok(), "{method}: {name}");
        }
    }
    for encoded in [
        "=?base64?YQ=?=",
        "=?base64?YR==?=",
        "=?base64?/w==?=",
        " padded ",
    ] {
        let mut call = request("tools/call", Some("a"));
        call.headers.push(header("Mcp-Name", encoded));
        assert_mismatch(&call);
    }
}

#[test]
fn old_http_methods_and_bad_json_fail_without_session_creation() {
    for method in ["GET", "DELETE", "PUT", "HEAD"] {
        let mut call = request("server/discover", None);
        call.method = method.into();
        let response = error(&call, &[]);
        assert_eq!(response.status, 405);
        assert!(response.headers.contains(&("Allow".into(), "POST".into())));
    }
    let mut call = request("server/discover", None);
    call.headers.push(header("Mcp-Session-Id", "old-session"));
    call.headers.push(header("Last-Event-ID", "old-event"));
    assert!(parse(&call, &[]).is_ok());
    call.body = vec![255];
    assert_eq!(error(&call, &[]).status, 400);
    call.headers[0] = header("Content-Type", "text/plain");
    assert_eq!(error(&call, &[]).status, 415);
}

#[test]
fn unsupported_versions_still_require_consistent_headers() {
    let mut call = request("server/discover", None);
    call.body = String::from_utf8(call.body)
        .unwrap()
        .replace(super::super::VERSION, "2099-01-01")
        .into_bytes();
    // A current header with a future body is a mismatch, not version negotiation.
    assert_mismatch(&call);
    call.headers
        .retain(|h| !h.name.eq_ignore_ascii_case("mcp-protocol-version"));
    assert_mismatch(&call);
    call.headers
        .push(header("Mcp-Protocol-Version", "2099-01-01"));
    let response = error(&call, &[]);
    assert_eq!(response.status, 400);
    let body = String::from_utf8(response.body).unwrap();
    assert!(body.contains("-32022"));
    assert!(body.contains("2099-01-01"));
    assert!(body.contains(super::super::VERSION));
    assert!(body.contains("\"id\":7"));
    call.headers
        .push(header("Mcp-Protocol-Version", "2099-01-01"));
    assert_mismatch(&call);
}
