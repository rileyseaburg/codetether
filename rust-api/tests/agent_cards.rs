use codetether_api::{
    json::{self, Value},
    protocol::models::{AgentCard, WireModel},
};
#[test]
fn agent_cards_match_python_models() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/agent_cards.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let result = AgentCard::from_value(&case["input"]);
        if case.contains_key("invalid") {
            assert!(result.is_err(), "case {index} should fail");
        } else {
            let card = result.unwrap_or_else(|e| panic!("case {index}: {e:?}"));
            assert_eq!(card.stored_value(), case["stored"], "stored case {index}");
            assert_eq!(card.to_value(), case["wire"], "wire case {index}");
        }
    }
}
