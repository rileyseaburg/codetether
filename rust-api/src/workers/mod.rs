//! Notify-time worker routing. Eligibility is not a claim, identity proof, or
//! authorization grant; durable claim-time checks remain mandatory.
mod connected;
mod freshness;
pub use freshness::worker_recent;
mod persona;
pub(crate) mod release;
use crate::{json::Value, protocol::models::python_text};
pub use connected::{ConnectedRegistry, ConnectedWorker, Connection, Error, Registration, Removal};
pub use persona::{Profile, ScopeError, ScopedTask, scope_task};
pub use release::{ReleaseError, ReleaseOutcome, ReleasePlan, ReleaseSnapshot, plan_release};
pub struct Worker<'a> {
    pub id: &'a str,
    pub agent_name: &'a str,
    pub busy: bool,
    pub codebases: &'a [String],
    pub capabilities: &'a [String],
}
pub struct Task<'a> {
    pub codebase_id: Option<&'a str>,
    pub target_agent: Option<&'a str>,
    pub target_worker: Option<&'a str>,
    pub agent_type: Option<&'a str>,
    pub required_capabilities: &'a [String],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eligibility {
    Eligible,
    Ineligible,
    NeedsOwnershipLookup,
}
/// None means ownership has not been resolved, never implicit permission.
/// Use the authoritative codebase registry to resolve NeedsOwnershipLookup.
pub fn notification_eligibility(
    worker: &Worker<'_>,
    task: &Task<'_>,
    owns_codebase: Option<bool>,
) -> Eligibility {
    if worker.busy
        || task
            .target_worker
            .filter(|v| !v.is_empty())
            .is_some_and(|id| id != worker.id)
        || task
            .target_agent
            .filter(|v| !v.is_empty())
            .is_some_and(|name| name != worker.agent_name)
    {
        return Eligibility::Ineligible;
    }
    if let Some(codebase) = task.codebase_id.filter(|v| !v.is_empty()) {
        let exempt = matches!(codebase, "global" | "__pending__")
            || is_clone_task(task.agent_type)
            || worker.codebases.iter().any(|id| id == codebase)
            || (task.target_agent.filter(|v| !v.is_empty()) == Some(worker.agent_name)
                && has_persistent_workspace(task.required_capabilities)
                && has_persistent_workspace(worker.capabilities));
        if !exempt {
            match owns_codebase {
                None => return Eligibility::NeedsOwnershipLookup,
                Some(false) => return Eligibility::Ineligible,
                Some(true) => {}
            }
        }
    }
    // Python notify-time matching is literal. Claim-time normalization below
    // expands aliases, but applying it here would change existing behavior.
    if task
        .required_capabilities
        .iter()
        .any(|required| !worker.capabilities.contains(required))
    {
        Eligibility::Ineligible
    } else {
        Eligibility::Eligible
    }
}
pub fn is_clone_task(agent_type: Option<&str>) -> bool {
    agent_type == Some("clone_repo")
}
pub fn target_agent_mismatch(worker: Option<&str>, target: Option<&str>) -> bool {
    target
        .filter(|s| !s.is_empty())
        .is_some_and(|target| Some(target) != worker)
}
pub fn has_persistent_workspace(capabilities: &[String]) -> bool {
    capabilities.iter().any(|cap| {
        matches!(
            cap.as_str(),
            "persistent-workspace" | "persistent_workspace" | "persistent" | "harvester"
        )
    })
}
/// Claim-time normalization, retaining first occurrence order and aliases.
pub fn normalize_capabilities(value: &Value) -> Vec<String> {
    let inputs = match value {
        Value::String(_) => std::slice::from_ref(value),
        Value::Array(values) => values,
        _ => return vec![],
    };
    let mut capabilities = vec![];
    for input in inputs {
        let cap = python_text(input)
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
            .to_owned();
        if cap.is_empty() {
            continue;
        }
        if !capabilities.contains(&cap) {
            capabilities.push(cap.clone());
        }
        if matches!(
            cap.as_str(),
            "persistent-workspace" | "persistent_workspace" | "harvester"
        ) && !capabilities.iter().any(|v| v == "persistent")
        {
            capabilities.push("persistent".into());
        }
    }
    capabilities
}
