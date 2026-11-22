use codetether_api::{
    json::{Value, parse},
    protocol::models::{Task, WireModel},
    timestamp::Timestamp,
};

#[test]
fn matches_python_task_validation_and_both_projections() {
    let now = Timestamp::from_value(&Value::String("2026-11-22T12:00:00.123456".into())).unwrap();
    let Value::Array(cases) = parse(include_str!("fixtures/tasks.json")).unwrap() else {
        panic!("fixtures")
    };
    assert_eq!(cases.len(), 177);
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else {
            panic!("case")
        };
        let task = Task::from_value_at(&case["input"], &now);
        if case["expected"] == Value::Null {
            assert!(task.is_err(), "accepted fixture {index}");
        } else {
            let task = task.unwrap_or_else(|error| panic!("rejected fixture {index}: {error:?}"));
            assert_eq!(
                task.to_value(),
                case["expected"],
                "operational fixture {index}"
            );
            assert_eq!(task.a2a_value(), case["a2a"], "A2A fixture {index}");
            assert_eq!(Task::from_value_at(&task.to_value(), &now).unwrap(), task);
        }
    }
}

#[test]
fn a2a_projection_excludes_internal_execution_fields() {
    let input=parse(r#"{"id":"t","status":"pending","worker_id":"internal","model_ref":"private","progress":0.5}"#).unwrap();
    let task = Task::from_value(&input).unwrap();
    let Value::Object(wire) = task.a2a_value() else {
        panic!("wire")
    };
    assert_eq!(wire.len(), 6);
    assert!(!wire.contains_key("worker_id"));
    assert!(!wire.contains_key("model_ref"));
    assert!(!wire.contains_key("progress"));
    let Value::Object(status) = &wire["status"] else {
        panic!("status")
    };
    assert_eq!(status["state"], Value::String("submitted".into()));
    let Value::Object(stored) = task.to_value() else {
        panic!("stored")
    };
    assert_eq!(stored["status"], Value::String("pending".into()));
}
