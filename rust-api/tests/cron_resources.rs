use codetether_api::{
    cron::{Config, Job, resource_name},
    json::{self, Object, Value},
};
fn object(v: &Value) -> &Object {
    let Value::Object(v) = v else { panic!() };
    v
}
fn array(v: &Value) -> &[Value] {
    let Value::Array(v) = v else { panic!() };
    v
}
fn text(v: &Value) -> &str {
    let Value::String(v) = v else { panic!() };
    v
}
fn optional(v: &Value) -> Option<&str> {
    if *v == Value::Null {
        None
    } else {
        Some(text(v))
    }
}
#[test]
fn resources_and_stable_names_match_python() {
    let fixture = json::parse(include_str!("fixtures/cron_resources.json")).unwrap();
    for (index, case) in array(&object(&fixture)["cases"]).iter().enumerate() {
        let case = object(case);
        let env = object(&case["env"]);
        let config = Config::from_lookup(|key| env.get(key).map(|v| text(v).to_owned()));
        if case.contains_key("invalid") {
            assert!(config.is_err(), "case {index}");
            continue;
        }
        let job = object(&case["job"]);
        let result = config.unwrap().resource(Job {
            id: text(&job["job_id"]),
            expression: text(&job["cron_expression"]),
            timezone: optional(&job["timezone"]),
            enabled: job["enabled"] == Value::Bool(true),
            tenant: optional(&job["tenant_id"]),
            namespace: text(&job["namespace"]),
        });
        assert_eq!(result, case["expected"], "case {index}");
    }
    for case in array(&object(&fixture)["names"]) {
        let case = object(case);
        assert_eq!(resource_name(text(&case["id"])), text(&case["expected"]));
    }
}
#[test]
fn missing_token_stops_resource_configuration() {
    assert!(Config::from_lookup(|_| None).is_err());
}
