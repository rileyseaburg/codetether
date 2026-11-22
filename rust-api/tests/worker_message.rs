use codetether_api::{
    conversations::worker_message,
    json::{self, Value},
};

#[test]
fn worker_records_match_python_field_projection() {
    let Value::Array(cases) =
        json::parse(include_str!("fixtures/worker_message_records.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let Value::Object(input) = &case["input"] else {
            panic!()
        };
        assert_eq!(
            Value::Object(worker_message::record(input, "session")),
            case["expected"],
            "fixture {index}"
        );
    }
}

#[test]
fn worker_content_matches_python_sync_handler() {
    let Value::Array(cases) =
        json::parse(include_str!("fixtures/worker_message_content.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let Value::Object(input) = &case["input"] else {
            panic!()
        };
        let actual = worker_message::content(input)
            .map(Value::String)
            .unwrap_or(Value::Null);
        assert_eq!(actual, case["expected"], "fixture {index}");
    }
}
