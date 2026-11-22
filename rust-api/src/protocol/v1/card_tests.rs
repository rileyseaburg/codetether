use super::{AgentCard, WireModel};
use crate::json::{self, Value};
const CARD: &str = r#"{
 "name":"CodeTether", "description":"Agent tasks", "version":"2.0.0",
 "supportedInterfaces":[
  {"url":"https://agent.example/a2a/jsonrpc","protocolBinding":"JSONRPC","protocolVersion":"1.0","tenant":"tenant"},
  {"url":"https://agent.example/a2a","protocolBinding":"HTTP+JSON","protocolVersion":"1.0"}
 ],
 "capabilities":{"streaming":true,"pushNotifications":false,"extendedAgentCard":true,
  "extensions":[{"uri":"urn:example:trace","required":false,"params":{"format":"trace"}}]},
 "defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],
 "skills":[{"id":"execute","name":"Execute","description":"Run a task","tags":["tasks"],
  "securityRequirements":[{"schemes":{"workload":{"list":[]}}}]}],
 "securitySchemes":{
  "login":{"openIdConnectSecurityScheme":{"openIdConnectUrl":"https://auth.example/.well-known/openid-configuration"}},
  "workload":{"mtlsSecurityScheme":{"description":"SPIFFE workload identity"}}
 },
 "securityRequirements":[{"schemes":{"login":{"list":["openid"]}}}],
 "signatures":[{"protected":"eyJhbGciOiJSUzI1NiJ9","signature":"c2ln","header":{"kid":"synthetic"}}]
}"#;
#[test]
fn current_card_preserves_interfaces_security_and_signature_metadata() {
    let input = json::parse(CARD).unwrap();
    assert_eq!(AgentCard::from_value(&input).unwrap().to_value(), input);
    let snake = CARD
        .replace("supportedInterfaces", "supported_interfaces")
        .replace("protocolBinding", "protocol_binding")
        .replace("protocolVersion", "protocol_version")
        .replace("securitySchemes", "security_schemes")
        .replace("securityRequirements", "security_requirements")
        .replace(
            "openIdConnectSecurityScheme",
            "open_id_connect_security_scheme",
        )
        .replace("openIdConnectUrl", "open_id_connect_url")
        .replace("mtlsSecurityScheme", "mtls_security_scheme")
        .replace("extendedAgentCard", "extended_agent_card");
    assert_eq!(
        AgentCard::from_value(&json::parse(&snake).unwrap())
            .unwrap()
            .to_value(),
        input
    );
}
#[test]
fn card_rejects_retired_fields_ambiguous_aliases_and_missing_interfaces() {
    for (key, value) in [
        ("url", "\"https://old.example\""),
        ("protocolVersion", "\"0.3\""),
        ("supported_interfaces", "[]"),
        ("supportedInterfaces", "[]"),
        ("capabilities", "{\"stateTransitionHistory\":true}"),
        (
            "signatures",
            "[{\"protected\":\"a\",\"signature\":\"bad=\"}]",
        ),
    ] {
        let Value::Object(mut row) = json::parse(CARD).unwrap() else {
            panic!()
        };
        row.insert(key.into(), json::parse(value).unwrap());
        assert!(AgentCard::from_value(&Value::Object(row)).is_err(), "{key}");
    }
    for required in [
        "name",
        "version",
        "capabilities",
        "skills",
        "defaultInputModes",
        "defaultOutputModes",
    ] {
        let Value::Object(mut row) = json::parse(CARD).unwrap() else {
            panic!()
        };
        row.remove(required);
        assert!(
            AgentCard::from_value(&Value::Object(row)).is_err(),
            "{required}"
        );
    }
}
#[test]
fn security_and_oauth_variants_are_current_oneofs() {
    for scheme in [
        r#"{"apiKeySecurityScheme":{"location":"header","name":"X-API-Key"}}"#,
        r#"{"httpAuthSecurityScheme":{"scheme":"Bearer","bearerFormat":"JWT"}}"#,
        r#"{"oauth2SecurityScheme":{"flows":{"authorizationCode":{"authorizationUrl":"https://auth.example/authorize","tokenUrl":"https://auth.example/token","scopes":{"openid":"Identity"},"pkceRequired":true}}}}"#,
        r#"{"oauth2SecurityScheme":{"flows":{"clientCredentials":{"tokenUrl":"https://auth.example/token","scopes":{}}}}}"#,
        r#"{"oauth2SecurityScheme":{"flows":{"deviceCode":{"deviceAuthorizationUrl":"https://auth.example/device","tokenUrl":"https://auth.example/token","scopes":{}}}}}"#,
    ] {
        let Value::Object(mut row) = json::parse(CARD).unwrap() else {
            panic!()
        };
        let Value::Object(mut schemes) = row.remove("securitySchemes").unwrap() else {
            panic!()
        };
        schemes.insert("login".into(), json::parse(scheme).unwrap());
        row.insert("securitySchemes".into(), Value::Object(schemes));
        let input = Value::Object(row);
        assert_eq!(AgentCard::from_value(&input).unwrap().to_value(), input);
    }
    for schemes in [
        r#"{"login":{"type":"http","scheme":"Bearer"}}"#,
        r#"{"login":{"httpAuthSecurityScheme":{"scheme":"Bearer"},"mtlsSecurityScheme":{}}}"#,
        r#"{"login":{"apiKeySecurityScheme":{"location":"body","name":"key"}}}"#,
        r#"{"login":{"oauth2SecurityScheme":{"flows":{"clientCredentials":{"tokenUrl":"https://auth.example/token","scopes":{}},"password":{}}}}}"#,
        r#"{}"#,
    ] {
        let Value::Object(mut row) = json::parse(CARD).unwrap() else {
            panic!()
        };
        // Isolate the security-shape error from the skill's workload reference.
        row.insert("skills".into(), Value::Array(vec![]));
        row.insert("securitySchemes".into(), json::parse(schemes).unwrap());
        assert!(
            AgentCard::from_value(&Value::Object(row)).is_err(),
            "{schemes}"
        );
    }
}

#[test]
fn skill_security_references_must_resolve_in_the_card() {
    let Value::Object(mut row) = json::parse(CARD).unwrap() else {
        panic!()
    };
    let Value::Object(mut schemes) = row.remove("securitySchemes").unwrap() else {
        panic!()
    };
    schemes.remove("workload");
    row.insert("securitySchemes".into(), Value::Object(schemes));
    let error = AgentCard::from_value(&Value::Object(row)).unwrap_err();
    assert_eq!(error.field, "securityRequirements");
}
