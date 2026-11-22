use codetether_api::{
    json::{self, Value},
    protocol::models::{Task, WireModel},
};
#[test]
fn task_rpc_payload_matches_python_default_model_dump() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/task_rpc_dump.json")).unwrap()
    else {
        panic!()
    };
    assert!(cases.len() > 50);
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let task = Task::from_value(&case["input"]).unwrap();
        assert_eq!(task.rpc_value(), case["expected"], "case {index}");
    }
}
