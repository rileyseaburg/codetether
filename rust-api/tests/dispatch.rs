use codetether_api::{
    dispatch::{self, Job},
    json::{self, Value},
    routing::Config,
};
#[test]
fn prepared_task_arguments_match_python_dispatch_calls() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/dispatch.json")).unwrap() else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let Value::String(mode) = &case["mode"] else {
            panic!()
        };
        let result = dispatch::prepare(
            &Config::default(),
            Job {
                id: "job-1",
                run_id: "run-1",
                name: "Fixture",
                template: &case["template"],
                tenant_id: Some("tenant-1"),
                user_id: Some("user-1"),
                trigger_mode: mode,
            },
        );
        if case.contains_key("error") {
            assert!(result.is_err(), "case {index}");
        } else {
            assert_eq!(
                Value::Object(result.unwrap().arguments),
                case["expected"],
                "case {index}"
            );
        }
    }
}
#[test]
fn absent_principals_are_not_invented() {
    let result = dispatch::prepare(
        &Config::default(),
        Job {
            id: "job",
            run_id: "run",
            name: "test",
            template: &Value::Null,
            tenant_id: None,
            user_id: Some(""),
            trigger_mode: "manual",
        },
    )
    .unwrap();
    let Value::Object(meta) = &result.arguments["metadata"] else {
        panic!()
    };
    assert!(!meta.contains_key("tenant_id"));
    assert!(!meta.contains_key("user_id"));
}
