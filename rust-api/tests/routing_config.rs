use codetether_api::{
    json::{self, Object, Value},
    routing::{Complexity, Config, Tier, WarningKind},
};
fn string_map(map: &std::collections::BTreeMap<String, String>) -> Value {
    Value::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect(),
    )
}
#[test]
fn environment_settings_match_python_helpers() {
    let Value::Array(cases) = json::parse(include_str!("fixtures/routing_config.json")).unwrap()
    else {
        panic!()
    };
    for (index, case) in cases.iter().enumerate() {
        let Value::Object(case) = case else { panic!() };
        let Value::Object(env) = &case["env"] else {
            panic!()
        };
        let loaded = Config::from_lookup(|key| match env.get(key) {
            Some(Value::String(v)) => Some(v.clone()),
            _ => None,
        });
        let config = loaded.config;
        let tiers = Value::Object(
            [Tier::Fast, Tier::Balanced, Tier::Heavy]
                .into_iter()
                .map(|tier| {
                    (
                        tier.as_str().into(),
                        Value::String(config.tier_models[&tier].clone()),
                    )
                })
                .collect(),
        );
        let actual = Value::Object(Object::from([
            ("quick".into(), config.scoring.quick_max_score.into()),
            ("deep".into(), config.scoring.deep_min_score.into()),
            ("auto".into(), Value::Bool(config.auto_model)),
            ("tiers".into(), tiers),
            ("models".into(), string_map(&config.personality_models)),
            ("agents".into(), string_map(&config.personality_agents)),
        ]));
        assert_eq!(actual, case["expected"], "case {index}");
    }
}
#[test]
fn diagnostics_redact_values_and_large_thresholds_preserve_comparisons() {
    let loaded = Config::from_lookup(|key| match key {
        "A2A_PERSONALITY_MODEL_MAP" | "A2A_ROUTING_QUICK_MAX_SCORE" => {
            Some("private-sentinel".into())
        }
        _ => None,
    });
    assert_eq!(loaded.warnings.len(), 2);
    assert_eq!(loaded.warnings[0].kind, WarningKind::InvalidInteger);
    assert!(!format!("{:?}", loaded.warnings).contains("private-sentinel"));
    let loaded = Config::from_lookup(|key| match key {
        "A2A_ROUTING_QUICK_MAX_SCORE" => Some("9".repeat(100)),
        _ => None,
    });
    assert!(loaded.warnings.is_empty());
    assert_eq!(
        loaded.config.scoring.infer(
            "security architecture migration",
            "swarm",
            12,
            &Object::new()
        ),
        Complexity::Quick
    );
    let loaded = Config::from_lookup(|key| match key {
        "A2A_ROUTING_QUICK_MAX_SCORE" => Some(format!("-{}", "9".repeat(100))),
        "A2A_ROUTING_DEEP_MIN_SCORE" => Some("-100".into()),
        _ => None,
    });
    assert_eq!(
        loaded.config.scoring.infer("", "build", 0, &Object::new()),
        Complexity::Deep
    );
}
#[test]
fn duplicate_json_keys_are_rejected_instead_of_ambiguously_selected() {
    let loaded = Config::from_lookup(|key| {
        (key == "A2A_PERSONALITY_MODEL_MAP")
            .then(|| r#"{"reviewer":"a/model","reviewer":"b/model"}"#.into())
    });
    assert!(loaded.config.personality_models.is_empty());
    assert_eq!(loaded.warnings.len(), 1);
}
