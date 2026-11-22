use super::*;

fn request(id: &str, version: &str, capabilities: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"server/discover","params":{{"_meta":{{"{PROTOCOL_VERSION}":"{version}","{CLIENT_CAPABILITIES}":{capabilities}}}}}}}"#
    )
}
fn discovery() -> Discovery {
    Discovery {
        name: "CodeTether".into(),
        version: "test".into(),
        capabilities: Object::new(),
        instructions: None,
    }
}

#[test]
fn discovery_uses_current_result_and_advertises_only_explicit_capabilities() {
    let call = Request::parse(&request("9007199254740993", VERSION, "{}")).unwrap();
    let result = discovery().respond(&call).unwrap();
    let expected = json::parse(&format!(r#"{{"jsonrpc":"2.0","id":9007199254740993,"result":{{"resultType":"complete","supportedVersions":["{VERSION}"],"capabilities":{{}},"_meta":{{"{SERVER_INFO}":{{"name":"CodeTether","version":"test"}}}}}}}}"#)).unwrap();
    assert_eq!(result, expected);
    let mut configured = discovery();
    configured
        .capabilities
        .insert("tools".into(), Value::Object(Object::new()));
    configured.instructions = Some("Use explicit task IDs".into());
    let encoded = json::encode(&configured.respond(&call).unwrap());
    assert!(encoded.contains("\"tools\":{}"));
    assert!(encoded.contains("Use explicit task IDs"));
}

#[test]
fn each_request_requires_its_own_capabilities_and_version() {
    let first = Request::parse(&request(
        "1",
        VERSION,
        r#"{"extensions":{"io.example/tool":{"enabled":true}}}"#,
    ))
    .unwrap();
    assert!(first.client_capabilities.contains_key("extensions"));
    let second = Request::parse(&request("2", VERSION, "{}")).unwrap();
    assert!(second.client_capabilities.is_empty());
    for missing in [PROTOCOL_VERSION, CLIENT_CAPABILITIES] {
        let mut value = json::parse(&request("3", VERSION, "{}")).unwrap();
        let Value::Object(row) = &mut value else {
            unreachable!()
        };
        let Some(Value::Object(mut params)) = row.remove("params") else {
            unreachable!()
        };
        let Some(Value::Object(mut meta)) = params.remove("_meta") else {
            unreachable!()
        };
        meta.remove(missing);
        params.insert("_meta".into(), Value::Object(meta));
        row.insert("params".into(), Value::Object(params));
        let error = Request::parse(&json::encode(&value)).unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(error.id, Some(Value::from(3_i64)));
    }
    for capabilities in ["null", "[]", "true", "0", "\"tools\""] {
        assert_eq!(
            Request::parse(&request("1", VERSION, capabilities))
                .unwrap_err()
                .code,
            -32602
        );
    }
}

#[test]
fn unsupported_version_has_standard_code_and_retry_information() {
    for version in ["2025-11-25", "1900-01-01", "future"] {
        let error = Request::parse(&request("\"probe\"", version, "{}")).unwrap_err();
        assert_eq!(error.code, -32022);
        let expected = json::parse(&format!(r#"{{"jsonrpc":"2.0","id":"probe","error":{{"code":-32022,"message":"Unsupported protocol version","data":{{"supported":["{VERSION}"],"requested":"{version}"}}}}}}"#)).unwrap();
        assert_eq!(error.to_value(), expected);
    }
    let error = Request::parse(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#).unwrap_err();
    assert_eq!(error.code, -32601);
    assert!(error.message.contains(VERSION));
}

#[test]
fn malformed_envelopes_never_become_requests() {
    for id in ["null", "true", "{}", "[]", "1.5"] {
        let error = Request::parse(&request(id, VERSION, "{}")).unwrap_err();
        assert_eq!(error.code, -32600);
        assert_eq!(error.id, None);
    }
    for input in [
        "[]",
        "null",
        "{}",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    ] {
        assert_eq!(Request::parse(input).unwrap_err().code, -32600);
    }
    assert_eq!(Request::parse("{").unwrap_err().code, -32700);
    assert_eq!(
        Request::parse(r#"{"id":1,"id":2}"#).unwrap_err().code,
        -32700
    );
    // Errors do not echo untrusted malformed content.
    assert!(
        !json::encode(&Request::parse("private-token").unwrap_err().to_value())
            .contains("private-token")
    );
}

#[test]
fn discovery_rejects_other_methods_and_parameters_without_executing_them() {
    let mut call = Request::parse(&request("1", VERSION, "{}")).unwrap();
    call.params
        .insert("command".into(), Value::String("not executed".into()));
    assert_eq!(discovery().respond(&call).unwrap_err().code, -32602);
    call.method = "tools/call".into();
    assert_eq!(discovery().respond(&call).unwrap_err().code, -32601);
}

#[test]
fn numeric_ids_are_integral_without_float_rounding() {
    for id in [
        "1.0",
        "10e-1",
        "1e3",
        "-0.0",
        "9007199254740993",
        "0e-999999999999999999999",
    ] {
        let call = Request::parse(&request(id, VERSION, "{}")).unwrap();
        assert_eq!(json::encode(&call.id), id);
    }
    for id in [
        "0.1",
        "1e-3",
        "9007199254740993.1",
        "1e-999999999999999999999",
    ] {
        assert_eq!(
            Request::parse(&request(id, VERSION, "{}"))
                .unwrap_err()
                .code,
            -32600
        );
    }
}
