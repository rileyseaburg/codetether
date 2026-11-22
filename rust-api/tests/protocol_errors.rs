use codetether_api::json::{Value, encode, parse};
use codetether_api::protocol::errors::{ErrorKind, ProtocolError};
use std::collections::BTreeMap;

fn object(value: &Value) -> &BTreeMap<String, Value> {
    match value {
        Value::Object(fields) => fields,
        _ => panic!("expected fixture object"),
    }
}

fn string(value: &Value) -> &str {
    match value {
        Value::String(text) => text,
        _ => panic!("expected fixture string"),
    }
}

fn optional_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        _ => Some(string(value).to_owned()),
    }
}

#[test]
fn matches_captured_python_error_formatters() {
    let Value::Array(cases) = parse(include_str!("fixtures/errors.json")).unwrap() else {
        panic!("expected fixture array");
    };
    assert_eq!(cases.len(), 405);
    for (index, case) in cases.iter().enumerate() {
        let fields = object(case);
        let kind = ErrorKind::from_name(string(&fields["kind"])).unwrap();
        assert_eq!(Value::from(kind.code()), fields["code"]);
        assert_eq!(ErrorKind::from_code(kind.code()), Some(kind));
        let mut error = ProtocolError::new(kind, Some(string(&fields["message"]).to_owned()));
        error.data = Some(fields["data"].clone());
        error.task_id = optional_string(&fields["task_id"]);
        let rpc = error.to_jsonrpc_error(fields["request_id"].clone());
        assert_eq!(rpc, fields["jsonrpc"], "JSON-RPC fixture {index}");
        assert_eq!(parse(&encode(&rpc)).unwrap(), rpc);
        let problem =
            error.to_http_response(true, Some("/v1/tasks/fixture"), "2026-11-22T12:00:00+00:00");
        assert_eq!(problem.body, fields["problem"], "problem fixture {index}");
        assert_eq!(problem.content_type, "application/problem+json");
        let plain = error.to_http_response(false, None, "unused");
        assert_eq!(plain.body, fields["http_body"], "HTTP fixture {index}");
        assert_eq!(plain.content_type, string(&fields["http_content_type"]));
        assert_eq!(Value::from(i64::from(plain.status)), fields["http_status"]);
        assert_eq!(problem.status, plain.status);
    }
}

#[test]
fn registry_and_default_message_are_explicit() {
    assert_eq!(ErrorKind::from_code(1234), None);
    assert_eq!(ErrorKind::from_name("typo"), None);
    let error = ProtocolError::new(ErrorKind::TaskNotFound, Some(String::new()));
    assert_eq!(error.message, "Task not found");
    assert_eq!(error.kind.http_status(), 404);
    assert_eq!(
        ProtocolError::new(ErrorKind::Internal, None).message,
        "Internal error"
    );
}
