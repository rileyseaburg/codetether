use codetether_api::{
    json::{self, Object, Value},
    routing::{Config, Request, Tier, normalize_model_ref},
};
fn obj(v: &Value) -> &Object {
    let Value::Object(v) = v else { panic!() };
    v
}
fn text(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::String(v)) => Some(v),
        _ => None,
    }
}
fn array(v: &Value) -> &[Value] {
    let Value::Array(v) = v else { panic!() };
    v
}
#[test]
fn model_selection_and_metadata_match_python() {
    let fixtures = json::parse(include_str!("fixtures/routing_selection.json")).unwrap();
    let fixtures = obj(&fixtures);
    for (index, case) in array(&fixtures["cases"]).iter().enumerate() {
        let c = obj(case);
        let raw = obj(&c["config"]);
        let mut config = Config {
            auto_model: raw.get("auto") == Some(&Value::Bool(true)),
            ..Config::default()
        };
        for (key, map) in [
            ("models", &mut config.personality_models),
            ("agents", &mut config.personality_agents),
        ] {
            if let Some(Value::Object(values)) = raw.get(key) {
                for (k, v) in values.iter() {
                    map.insert(k.clone(), text(Some(v)).unwrap().into());
                }
            }
        }
        if let Some(Value::Object(tiers)) = raw.get("tiers") {
            for (k, v) in tiers.iter() {
                config
                    .tier_models
                    .insert(Tier::parse(k).unwrap(), text(Some(v)).unwrap().into());
            }
        }
        let r = obj(&c["request"]);
        let empty = Object::new();
        let meta = match r.get("metadata") {
            Some(v) => obj(v),
            None => &empty,
        };
        let result = config.select(Request {
            prompt: text(r.get("prompt")).unwrap_or(""),
            agent_type: text(r.get("agent_type")).unwrap_or("build"),
            file_count: 0,
            metadata: meta,
            model: text(r.get("model")),
            model_ref: text(r.get("model_ref")),
            target_agent: text(r.get("target_agent_name")),
            personality: text(r.get("worker_personality")),
        });
        if c.contains_key("error") {
            assert!(result.is_err(), "case {index}");
        } else {
            let (decision, metadata) = result.unwrap_or_else(|e| panic!("case {index}: {e:?}"));
            assert_eq!(decision.to_value(), c["decision"], "decision {index}");
            assert_eq!(Value::Object(metadata), c["metadata"], "metadata {index}");
        }
    }
    for c in array(&fixtures["normalized"]) {
        let c = obj(c);
        assert_eq!(
            normalize_model_ref(text(c.get("input")).unwrap())
                .map(Value::String)
                .unwrap_or(Value::Null),
            c["expected"]
        );
    }
}

#[test]
fn qualified_model_references_keep_reasoning_suffixes() {
    use codetether_api::routing::to_provider_model;
    for value in [
        "openai-codex/gpt-5.6-sol-fast:max",
        "openai-codex:gpt-5.6-sol-fast:max",
    ] {
        let normalized = normalize_model_ref(value).unwrap();
        assert_eq!(normalized, "openai-codex:gpt-5.6-sol-fast:max");
        assert_eq!(
            to_provider_model(&normalized),
            "openai-codex/gpt-5.6-sol-fast:max"
        );
    }
    let metadata = Object::new();
    let (decision, enriched) = Config::default()
        .select(Request {
            prompt: "Fix a typo",
            agent_type: "build",
            file_count: 0,
            metadata: &metadata,
            model: None,
            model_ref: Some("openai-codex/gpt-5.6-sol-fast:max"),
            target_agent: None,
            personality: None,
        })
        .unwrap();
    assert_eq!(
        decision.model_ref.as_deref(),
        Some("openai-codex:gpt-5.6-sol-fast:max")
    );
    assert_eq!(
        enriched["model"],
        Value::String("openai-codex/gpt-5.6-sol-fast:max".into())
    );
    assert_eq!(
        enriched["required_capabilities"],
        Value::Array(vec![Value::String("persistent".into())])
    );
}
