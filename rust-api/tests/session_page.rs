use codetether_api::{
    conversations::session_page,
    json::{self, Value},
};
#[test]
fn pagination_matches_python_list_endpoint() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/session_pages.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let Value::Array(values) = &case["sessions"] else {
            panic!()
        };
        let sessions = values
            .iter()
            .map(|v| {
                let Value::Object(o) = v else { panic!() };
                o.clone()
            })
            .collect::<Vec<_>>();
        let number = |key: &str| {
            let Value::Number(n) = &case[key] else {
                panic!()
            };
            n.as_str().parse::<i64>().unwrap()
        };
        let query = match &case["q"] {
            Value::String(q) => Some(q.as_str()),
            _ => None,
        };
        let result = session_page::page(
            &sessions,
            number("limit"),
            number("offset"),
            query,
            "worker_sync",
            Value::String("now".into()),
        );
        if case["error"] == Value::Bool(true) {
            assert!(result.is_err(), "fixture {index}");
        } else {
            assert_eq!(result.unwrap(), case["expected"], "fixture {index}");
        }
    }
}
