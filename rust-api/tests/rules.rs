use codetether_api::{
    json::{self, Value},
    rules::{self, Error},
};
#[test]
fn predicates_match_python_reference() {
    let Value::Object(fixtures) =
        json::parse(include_str!("fixtures/rule_predicates.json")).unwrap()
    else {
        panic!()
    };
    let Value::Array(filters) = &fixtures["filters"] else {
        panic!()
    };
    for (index, case) in filters.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let result = rules::matches_filter(Some(&case["filter"]), &case["event"]);
        if case.contains_key("error") {
            assert_eq!(result, Err(Error::InvalidFilter), "filter {index}");
        } else {
            assert_eq!(
                result.unwrap(),
                case["expected"] == Value::Bool(true),
                "filter {index}"
            );
        }
    }
    let Value::Array(thresholds) = &fixtures["thresholds"] else {
        panic!()
    };
    for (index, case) in thresholds.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let (Value::String(condition), Value::String(status), Value::Object(result)) =
            (&case["condition"], &case["status"], &case["result"])
        else {
            panic!()
        };
        assert_eq!(
            rules::threshold_matches(condition, status, result),
            case["expected"] == Value::Bool(true),
            "threshold {index}"
        );
    }
    assert_eq!(rules::matches_filter(None, &Value::Null), Ok(true));
}
