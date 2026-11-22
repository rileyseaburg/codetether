use codetether_api::{
    conversations::session_merge,
    json::{self, Object, Value},
};
fn rows(value: &Value) -> Vec<Object> {
    let Value::Array(rows) = value else { panic!() };
    rows.iter()
        .map(|v| {
            let Value::Object(o) = v else { panic!() };
            o.clone()
        })
        .collect()
}
#[test]
fn merged_fields_and_order_match_python() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/session_merge.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let result = session_merge::merge(&rows(&case["source"]), &rows(&case["persisted"]));
        assert_eq!(result, rows(&case["expected"]), "fixture {index}");
    }
}
