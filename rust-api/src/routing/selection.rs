use super::{Complexity, Scoring, Tier, ensure_runtime, resolve_tier, truthy, whitespace};
use crate::json::{self, Object, Value};
use std::collections::BTreeMap;
#[derive(Clone, Default)]
pub struct Config {
    pub post_clone_jobs: Vec<crate::task_jobs::Scope>,
    pub scoring: Scoring,
    pub auto_model: bool,
    pub tier_models: BTreeMap<Tier, String>,
    pub personality_models: BTreeMap<String, String>,
    pub personality_agents: BTreeMap<String, String>,
}
pub struct Request<'a> {
    pub prompt: &'a str,
    pub agent_type: &'a str,
    pub file_count: usize,
    pub metadata: &'a Object,
    pub model: Option<&'a str>,
    pub model_ref: Option<&'a str>,
    pub target_agent: Option<&'a str>,
    pub personality: Option<&'a str>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub complexity: Complexity,
    pub tier: Tier,
    pub model_ref: Option<String>,
    pub model_source: &'static str,
    pub target_agent: Value,
    pub personality: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRoutingMetadata,
}
impl Decision {
    pub fn to_value(&self) -> Value {
        Value::Object(Object::from([
            (
                "complexity".into(),
                Value::String(self.complexity.as_str().into()),
            ),
            (
                "model_tier".into(),
                Value::String(self.tier.as_str().into()),
            ),
            ("model_ref".into(), optional(self.model_ref.as_deref())),
            (
                "model_source".into(),
                Value::String(self.model_source.into()),
            ),
            ("target_agent_name".into(), self.target_agent.clone()),
            (
                "worker_personality".into(),
                optional(self.personality.as_deref()),
            ),
        ]))
    }
}
impl Config {
    pub fn select(&self, input: Request<'_>) -> Result<(Decision, Object), Error> {
        let meta = input.metadata;
        let complexity = self.scoring.infer(
            input.prompt,
            if input.agent_type.is_empty() {
                "build"
            } else {
                input.agent_type
            },
            input.file_count,
            meta,
        );
        let tier = resolve_tier(complexity, meta);
        let personality = input
            .personality
            .filter(|v| !v.is_empty())
            .or_else(|| {
                ["worker_personality", "personality", "agent_personality"]
                    .into_iter()
                    .find_map(|key| {
                        text(meta.get(key)).filter(|v| !v.trim_matches(whitespace).is_empty())
                    })
            })
            .map(|v| v.trim_matches(whitespace))
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let mut target = input
            .target_agent
            .filter(|v| !v.is_empty())
            .map(|v| Value::String(v.into()))
            .or_else(|| meta.get("target_agent_name").filter(|v| truthy(v)).cloned())
            .or_else(|| meta.get("agent_name").cloned())
            .unwrap_or(Value::Null);
        if !truthy(&target)
            && let Some(personality) = &personality
        {
            target = Value::String(
                self.personality_agents
                    .get(&personality.to_lowercase())
                    .unwrap_or(personality)
                    .clone(),
            );
        }
        let mut model = [
            input.model_ref,
            input.model,
            text(meta.get("model_ref")),
            text(meta.get("model")),
        ]
        .into_iter()
        .flatten()
        .find_map(normalize_model_ref);
        let mut source = if model.is_some() { "explicit" } else { "none" };
        if model.is_none()
            && let Some(personality) = &personality
        {
            model = self
                .personality_models
                .get(&personality.to_lowercase())
                .and_then(|v| normalize_model_ref(v));
            if model.is_some() {
                source = "personality_map";
            }
        }
        if model.is_none() && self.auto_model {
            model = self
                .tier_models
                .get(&tier)
                .and_then(|v| normalize_model_ref(v));
            if model.is_some() {
                source = "tier_map";
            }
        }
        let decision = Decision {
            complexity,
            tier,
            model_ref: model,
            model_source: source,
            target_agent: target,
            personality,
        };
        let mut enriched = ensure_runtime(meta, Some(input.agent_type));
        let mut routing = routing_object(enriched.get("routing"))?;
        let Value::Object(fields) = decision.to_value() else {
            unreachable!()
        };
        for (key, value) in fields.iter() {
            routing.insert(key.clone(), value.clone());
        }
        routing.insert(
            "policy".into(),
            Value::String("a2a.task_orchestration.v1".into()),
        );
        enriched.insert("routing".into(), Value::Object(routing));
        enriched.insert(
            "complexity".into(),
            Value::String(complexity.as_str().into()),
        );
        enriched.insert("model_tier".into(), Value::String(tier.as_str().into()));
        if let Some(personality) = &decision.personality {
            setdefault(
                &mut enriched,
                "worker_personality",
                Value::String(personality.clone()),
            );
        }
        if truthy(&decision.target_agent) {
            setdefault(
                &mut enriched,
                "target_agent_name",
                decision.target_agent.clone(),
            );
        }
        if let Some(model) = &decision.model_ref {
            enriched.insert("model_ref".into(), Value::String(model.clone()));
            setdefault(
                &mut enriched,
                "model",
                Value::String(to_provider_model(model)),
            );
        }
        Ok((decision, enriched))
    }
}
fn text(value: Option<&Value>) -> Option<&str> {
    if let Some(Value::String(value)) = value {
        Some(value)
    } else {
        None
    }
}
fn optional(value: Option<&str>) -> Value {
    value
        .map(|v| Value::String(v.into()))
        .unwrap_or(Value::Null)
}
fn setdefault(object: &mut Object, key: &str, value: Value) {
    if !object.contains_key(key) {
        object.insert(key.into(), value);
    }
}
fn routing_object(value: Option<&Value>) -> Result<Object, Error> {
    match value {
        None => Ok(Object::new()),
        Some(value) if !truthy(value) => Ok(Object::new()),
        Some(Value::Object(object)) => Ok(object.clone()),
        Some(Value::Array(pairs)) => {
            let mut object = Object::new();
            for pair in pairs {
                let Value::Array(pair) = pair else {
                    return Err(Error::InvalidRoutingMetadata);
                };
                let [Value::String(key), value] = pair.as_slice() else {
                    return Err(Error::InvalidRoutingMetadata);
                };
                object.insert(key.clone(), value.clone());
            }
            Ok(object)
        }
        _ => Err(Error::InvalidRoutingMetadata),
    }
}
/// Preserve reasoning qualifiers after the provider separator.
pub fn normalize_model_ref(value: &str) -> Option<String> {
    let value = value.trim_matches(whitespace);
    let slash = value.find('/');
    let colon = value.find(':');
    let separator = if slash.is_some_and(|i| i > 0 && colon.is_none_or(|c| i < c)) {
        Some('/')
    } else if colon.is_some_and(|i| i > 0) {
        Some(':')
    } else {
        None
    };
    if let Some(separator) = separator {
        let (provider, model) = value.split_once(separator)?;
        return join(provider, model);
    }
    let selectors = SELECTORS.get_or_init(|| {
        match json::parse(include_str!("selectors.json")).expect("bundled model selectors") {
            Value::Object(map) => map,
            _ => unreachable!(),
        }
    });
    let resolved = text(selectors.get(&value.to_lowercase())).unwrap_or(value);
    let (provider, model) = resolved.split_once('/')?;
    join(provider, model)
}
static SELECTORS: std::sync::OnceLock<Object> = std::sync::OnceLock::new();
fn join(provider: &str, model: &str) -> Option<String> {
    let provider = provider.trim_matches(whitespace);
    let model = model.trim_matches(whitespace);
    if provider.is_empty() || model.is_empty() {
        None
    } else {
        Some(format!("{provider}:{model}"))
    }
}
pub fn to_provider_model(value: &str) -> String {
    value.replacen(':', "/", 1)
}
