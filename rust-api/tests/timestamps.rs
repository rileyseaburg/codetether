use codetether_api::json::{Value, parse};
use codetether_api::timestamp::Timestamp;

#[test]
fn matches_python_datetime_conversion() {
    let Value::Array(cases) = parse(include_str!("fixtures/timestamps.json")).unwrap() else {
        panic!("fixture")
    };
    assert_eq!(cases.len(), 288);
    for (i, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else {
            panic!("case")
        };
        let result = Timestamp::from_value(&case["input"]);
        if case["expected"] == Value::Null {
            assert!(result.is_err(), "accepted fixture {i}: {:?}", case["input"]);
        } else {
            let timestamp =
                result.unwrap_or_else(|_| panic!("rejected fixture {i}: {:?}", case["input"]));
            let Value::Object(expected) = &case["expected"] else {
                panic!("expected")
            };
            assert_eq!(
                Value::String(timestamp.isoformat()),
                expected["iso"],
                "ISO fixture {i}"
            );
            assert_eq!(
                Value::String(timestamp.json_string()),
                expected["json"],
                "JSON fixture {i}"
            );
        }
    }
}

#[test]
fn current_naive_utc_roundtrips() {
    let now = Timestamp::now_naive_utc().unwrap();
    assert!(!now.json_string().ends_with('Z'));
    assert_eq!(
        Timestamp::from_value(&Value::String(now.json_string())).unwrap(),
        now
    );
}
