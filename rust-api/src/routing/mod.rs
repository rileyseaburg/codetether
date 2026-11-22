//! Pure task-orchestration policy. Model selection, tenant authorization, and
//! durable dispatch must be applied separately by the execution service.
mod config;
mod selection;
use crate::{
    json::{Object, Value},
    protocol::models::python_text,
};
pub use config::{Loaded, Warning, WarningKind};
pub use selection::{Config, Decision, Error, Request, normalize_model_ref, to_provider_model};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Complexity {
    Quick,
    Standard,
    Deep,
}
impl Complexity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Standard => "standard",
            Self::Deep => "deep",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Fast,
    Balanced,
    Heavy,
}
impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Heavy => "heavy",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value
            .trim_matches(whitespace)
            .to_lowercase()
            .replace(' ', "_")
            .as_str()
        {
            "quick" | "fast" | "small" | "cheap" => Some(Self::Fast),
            "standard" | "balanced" | "medium" | "default" => Some(Self::Balanced),
            "deep" | "heavy" | "large" | "expensive" => Some(Self::Heavy),
            _ => None,
        }
    }
}
/// Explicit configuration, avoiding ambient process-environment changes.
#[derive(Clone, Copy, Debug)]
pub struct Scoring {
    pub quick_max_score: i64,
    pub deep_min_score: i64,
}
impl Default for Scoring {
    fn default() -> Self {
        Self {
            quick_max_score: 1,
            deep_min_score: 6,
        }
    }
}
impl Scoring {
    pub fn infer(
        &self,
        prompt: &str,
        agent_type: &str,
        file_count: usize,
        metadata: &Object,
    ) -> Complexity {
        if let Some(Value::String(explicit)) = metadata.get("complexity") {
            match explicit.trim_matches(whitespace).to_lowercase().as_str() {
                "quick" => return Complexity::Quick,
                "standard" => return Complexity::Standard,
                "deep" => return Complexity::Deep,
                _ => {}
            }
        }
        let length = prompt.chars().count();
        let mut score = if length > 3500 {
            4
        } else if length > 1200 {
            2
        } else if length < 200 {
            -1
        } else {
            0
        };
        score += if file_count >= 12 {
            3
        } else if file_count >= 5 {
            1
        } else {
            0
        };
        if metadata.get("resume_session_id").is_some_and(truthy) {
            score += 1;
        }
        if matches!(agent_type, "swarm" | "ralph" | "plan" | "architect") {
            score += 2;
        }
        let text = prompt.to_lowercase();
        for hint in [
            "refactor",
            "architecture",
            "distributed",
            "migration",
            "multi-step",
            "orchestrat",
            "incident",
            "root cause",
            "benchmark",
            "performance",
            "security",
            "long running",
        ] {
            if text.contains(hint) {
                score += 2;
            }
        }
        for hint in [
            "typo", "rename", "quick", "small", "minor", "lint", "format", "readme", "one line",
        ] {
            if text.contains(hint) {
                score -= 1;
            }
        }
        if score <= self.quick_max_score {
            Complexity::Quick
        } else if score >= self.deep_min_score {
            Complexity::Deep
        } else {
            Complexity::Standard
        }
    }
}
/// Preserve Python's order: apply minimum first, then maximum. A conflicting
/// maximum wins; these routing hints are not an authorization policy.
pub fn resolve_tier(complexity: Complexity, metadata: &Object) -> Tier {
    let baseline = match complexity {
        Complexity::Quick => Tier::Fast,
        Complexity::Standard => Tier::Balanced,
        Complexity::Deep => Tier::Heavy,
    };
    let chosen = metadata_str(metadata, &["model_tier", "tier", "routing_model_tier"])
        .and_then(Tier::parse)
        .unwrap_or(baseline);
    let mut min = if complexity == Complexity::Deep {
        Some(Tier::Balanced)
    } else {
        None
    };
    let mut max = if complexity == Complexity::Quick {
        Some(Tier::Fast)
    } else {
        None
    };
    if let Some(hint) = metadata_str(metadata, &["budget_tier", "budget", "routing_budget"]) {
        let hint = hint.to_lowercase();
        if matches!(
            hint.as_str(),
            "low" | "cheap" | "cost" | "minimal" | "strict"
        ) {
            cap(&mut max, Tier::Balanced);
        }
        if matches!(hint.as_str(), "minimal" | "strict") {
            cap(&mut max, Tier::Fast);
        }
        if matches!(hint.as_str(), "high" | "premium") {
            floor(&mut min, Tier::Balanced);
        }
    }
    if let Some(hint) = metadata_str(
        metadata,
        &[
            "latency_preference",
            "latency",
            "latency_sla",
            "routing_latency",
        ],
    ) {
        match hint.to_lowercase().as_str() {
            "low" | "urgent" | "realtime" | "realtime_ms" => cap(&mut max, Tier::Balanced),
            "batch" | "throughput" | "quality" => floor(&mut min, Tier::Balanced),
            _ => {}
        }
    }
    if let Some(hint) = metadata_str(
        metadata,
        &["quality_preference", "quality", "routing_quality"],
    ) {
        match hint.to_lowercase().as_str() {
            "max" | "highest" | "best" => floor(&mut min, Tier::Heavy),
            "high" | "accuracy" => floor(&mut min, Tier::Balanced),
            _ => {}
        }
    }
    if let Some(tier) = metadata_str(metadata, &["min_model_tier"]).and_then(Tier::parse) {
        floor(&mut min, tier);
    }
    if let Some(tier) = metadata_str(metadata, &["max_model_tier"]).and_then(Tier::parse) {
        cap(&mut max, tier);
    }
    chosen
        .max(min.unwrap_or(Tier::Fast))
        .min(max.unwrap_or(Tier::Heavy))
}
fn cap(value: &mut Option<Tier>, tier: Tier) {
    *value = Some(value.map_or(tier, |old| old.min(tier)));
}
fn floor(value: &mut Option<Tier>, tier: Tier) {
    *value = Some(value.map_or(tier, |old| old.max(tier)));
}
fn metadata_str<'a>(metadata: &'a Object, keys: &[&str]) -> Option<&'a str> {
    let nested = match metadata.get("routing") {
        Some(Value::Object(nested)) => Some(nested),
        _ => None,
    };
    // An existing null or non-string value masks later aliases and nested values.
    let value = keys
        .iter()
        .find_map(|key| metadata.get(*key))
        .or_else(|| nested.and_then(|nested| keys.iter().find_map(|key| nested.get(*key))));
    match value {
        Some(Value::String(text)) => {
            let text = text.trim_matches(whitespace);
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}
pub fn required_runtime(agent_type: Option<&str>) -> Option<&'static str> {
    match agent_type
        .unwrap_or("")
        .trim_matches(whitespace)
        .to_lowercase()
        .replace('_', "-")
        .as_str()
    {
        "build" | "review" | "verify" | "fix" | "forage" | "ralph" | "swarm" | "go" => {
            Some("persistent")
        }
        _ => None,
    }
}
pub fn ensure_runtime(metadata: &Object, agent_type: Option<&str>) -> Object {
    let mut enriched = metadata.clone();
    let mut capabilities = match metadata.get("required_capabilities") {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(values)) => values
            .iter()
            .map(python_text)
            .filter(|s| !s.trim_matches(whitespace).is_empty())
            .collect(),
        _ => vec![],
    };
    if let Some(runtime) = required_runtime(agent_type)
        && !capabilities.iter().any(|cap| cap == runtime)
    {
        capabilities.push(runtime.into());
    }
    if !capabilities.is_empty() {
        enriched.insert(
            "required_capabilities".into(),
            Value::Array(capabilities.into_iter().map(Value::String).collect()),
        );
    }
    enriched
}
fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        Value::Number(n) => {
            if n.as_str().contains(['.', 'e', 'E']) {
                n.as_str().parse::<f64>().is_ok_and(|n| n != 0.0)
            } else {
                !matches!(n.as_str(), "0" | "-0")
            }
        }
    }
}
