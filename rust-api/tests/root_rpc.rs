use codetether_api::json::{Value, parse};
use codetether_api::protocol::rpc::{Request, RequestError, RequestId, Response};
use std::collections::BTreeMap;

fn object(value: &Value) -> &BTreeMap<String, Value> {
    match value {
        Value::Object(fields) => fields,
        _ => panic!("fixture object expected"),
    }
}
fn array(value: &Value) -> &[Value] {
    match value {
        Value::Array(items) => items,
        _ => panic!("fixture array expected"),
    }
}

#[test]
fn matches_python_request_and_response_models() {
    let fixture = parse(include_str!("fixtures/root_rpc.json")).unwrap();
    let fixture = object(&fixture);
    for case in array(&fixture["requests"]) {
        let case = object(case);
        let result = Request::from_value(case["input"].clone());
        if case["expected"] == Value::Null {
            assert_eq!(result, Err(RequestError::InvalidRequest));
        } else {
            assert_eq!(result.unwrap().to_value(), case["expected"]);
        }
    }
    for case in array(&fixture["responses"]) {
        let case = object(case);
        let id = RequestId::from_value(case["id"].clone()).unwrap();
        let response = Response::success(&id, case["result"].clone());
        assert_eq!(response.status, 200);
        assert_eq!(response.body, case["expected"]);
    }
    for case in array(&fixture["errors"]) {
        let case = object(case);
        let id = RequestId::from_value(case["id"].clone()).unwrap();
        let Value::Number(code) = &case["code"] else {
            panic!("code")
        };
        let code = code.as_str().parse::<i64>().unwrap();
        let Value::String(message) = &case["message"] else {
            panic!("message")
        };
        let response = Response::error(&id, code, message);
        assert_eq!(response.status, if code == -32603 { 500 } else { 400 });
        assert_eq!(response.body, case["expected"]);
    }
}

#[test]
fn decode_errors_are_bounded_and_do_not_include_request_data() {
    assert_eq!(Request::parse("not JSON"), Err(RequestError::Parse));
    assert_eq!(
        Request::parse(r#"{"method":null}"#),
        Err(RequestError::InvalidRequest)
    );
    assert_eq!(
        Request::parse(r#"{"method":"a","method":"b"}"#),
        Err(RequestError::Parse)
    );
    assert!(Request::parse(&" ".repeat(1024 * 1024 + 1)).is_err());
}

#[test]
fn numeric_ids_follow_python_normalization() {
    for (input, expected) in [
        ("1e2", "100"),
        ("-0", "0"),
        ("-0.0", "0"),
        ("9007199254740993", "9007199254740993"),
    ] {
        let request = Request::parse(&format!(r#"{{"method":"tasks/get","id":{input}}}"#)).unwrap();
        assert_eq!(request.id.value(), &parse(expected).unwrap());
    }
    for input in ["1e400", "3.25", "[]", "{}"] {
        assert!(Request::parse(&format!(r#"{{"method":"tasks/get","id":{input}}}"#)).is_err());
    }
}
