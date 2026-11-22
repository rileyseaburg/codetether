use codetether_api::{
    json::{self, Object, Value},
    routing::{self, Complexity, Scoring},
};
fn object(value: &Value) -> &Object {
    let Value::Object(v) = value else { panic!() };
    v
}
fn text(value: &Value) -> &str {
    let Value::String(v) = value else { panic!() };
    v
}
fn array(value: &Value) -> &[Value] {
    let Value::Array(v) = value else { panic!() };
    v
}
#[test]
fn routing_matches_python_complexity_tiers_and_worker_requirements() {
    let raw = json::parse(include_str!("fixtures/routing.json")).unwrap();
    let fixtures = object(&raw);
    for (index, case) in array(&fixtures["scoring"]).iter().enumerate() {
        let c = object(case);
        let Value::Number(files) = &c["files"] else {
            panic!()
        };
        assert_eq!(
            Scoring::default()
                .infer(
                    text(&c["prompt"]),
                    text(&c["agent"]),
                    files.as_str().parse().unwrap(),
                    object(&c["metadata"])
                )
                .as_str(),
            text(&c["expected"]),
            "scoring {index}"
        );
    }
    for (index, case) in array(&fixtures["tiers"]).iter().enumerate() {
        let c = object(case);
        let complexity = match text(&c["complexity"]) {
            "quick" => Complexity::Quick,
            "standard" => Complexity::Standard,
            _ => Complexity::Deep,
        };
        assert_eq!(
            routing::resolve_tier(complexity, object(&c["metadata"])).as_str(),
            text(&c["expected"]),
            "tier {index}"
        );
    }
    for (index, case) in array(&fixtures["runtimes"]).iter().enumerate() {
        let c = object(case);
        let agent = match &c["agent"] {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        };
        assert_eq!(
            routing::required_runtime(agent)
                .map(|s| Value::String(s.into()))
                .unwrap_or(Value::Null),
            c["runtime"],
            "runtime {index}"
        );
        assert_eq!(
            routing::ensure_runtime(object(&c["metadata"]), agent),
            *object(&c["expected"]),
            "capabilities {index}"
        );
    }
}
#[test]
fn custom_scoring_limits_are_explicit_and_quick_threshold_has_precedence() {
    let config = Scoring {
        quick_max_score: 100,
        deep_min_score: -100,
    };
    assert_eq!(
        config.infer(
            "security migration architecture",
            "swarm",
            12,
            &Object::new()
        ),
        Complexity::Quick
    );
}
