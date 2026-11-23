use super::{Config, Scoring, Tier, whitespace};
use crate::{
    compat::parse_integer,
    json::{self, Value},
};
use std::collections::BTreeMap;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarningKind {
    InvalidInteger,
    InvalidMap,
}
/// Diagnostics name the setting, never its content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Warning {
    pub setting: &'static str,
    pub kind: WarningKind,
}
pub struct Loaded {
    pub config: Config,
    pub warnings: Vec<Warning>,
}
impl Config {
    /// Read a configuration snapshot. No process environment is changed.
    pub fn from_env() -> Loaded {
        Self::from_lookup(|key| std::env::var(key).ok())
    }
    pub fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Loaded {
        let mut warnings = vec![];
        let quick = integer(&mut lookup, "A2A_ROUTING_QUICK_MAX_SCORE", 1, &mut warnings);
        let deep = integer(&mut lookup, "A2A_ROUTING_DEEP_MIN_SCORE", 6, &mut warnings);
        let auto_model = lookup("A2A_ROUTING_AUTO_MODEL").is_some_and(|value| {
            matches!(
                value.trim_matches(whitespace).to_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        });
        let mut tier_models = BTreeMap::new();
        for (tier, key) in [
            (Tier::Fast, "A2A_ROUTING_MODEL_FAST"),
            (Tier::Balanced, "A2A_ROUTING_MODEL_BALANCED"),
            (Tier::Heavy, "A2A_ROUTING_MODEL_HEAVY"),
        ] {
            tier_models.insert(
                tier,
                lookup(key)
                    .unwrap_or_default()
                    .trim_matches(whitespace)
                    .into(),
            );
        }
        let personality_models = map(&mut lookup, "A2A_PERSONALITY_MODEL_MAP", &mut warnings);
        let personality_agents = map(&mut lookup, "A2A_PERSONALITY_AGENT_MAP", &mut warnings);
        Loaded {
            config: Config {
                post_clone_jobs: vec![],
                scoring: Scoring {
                    quick_max_score: quick,
                    deep_min_score: deep,
                },
                auto_model,
                tier_models,
                personality_models,
                personality_agents,
            },
            warnings,
        }
    }
}
fn integer(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: &'static str,
    default: i64,
    warnings: &mut Vec<Warning>,
) -> i64 {
    let Some(raw) = lookup(key) else {
        return default;
    };
    if let Some(Value::Number(value)) = parse_integer(&raw) {
        // Scores are bounded small integers. Saturation preserves comparisons
        // with Python's arbitrarily large positive or negative thresholds.
        return value.as_str().parse::<i64>().unwrap_or_else(|_| {
            if value.as_str().starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            }
        });
    }
    warnings.push(Warning {
        setting: key,
        kind: WarningKind::InvalidInteger,
    });
    default
}
fn map(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: &'static str,
    warnings: &mut Vec<Warning>,
) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    let Some(raw) = lookup(key).filter(|raw| !raw.is_empty()) else {
        return result;
    };
    let Ok(Value::Object(object)) = json::parse(&raw) else {
        warnings.push(Warning {
            setting: key,
            kind: WarningKind::InvalidMap,
        });
        return result;
    };
    for (key, value) in object.iter() {
        if let Value::String(value) = value {
            let key = key.trim_matches(whitespace).to_lowercase();
            let value = value.trim_matches(whitespace);
            if !key.is_empty() && !value.is_empty() {
                result.insert(key, value.into());
            }
        }
    }
    result
}
