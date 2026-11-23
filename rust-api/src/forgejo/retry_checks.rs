//! Repository-required CI policy and settled result comparison.
use crate::json::{self, Object, Value};
use std::collections::BTreeSet;
pub fn required(source: &str, repository: &str) -> Vec<String> {
    let Ok(Value::Object(root)) = json::parse(source) else {
        return vec![];
    };
    let Some(Value::Array(checks)) = root.get(repository) else {
        return vec![];
    };
    if checks.is_empty() || checks.len() > 128 {
        return vec![];
    }
    let mut out = BTreeSet::new();
    for check in checks {
        let Value::String(name) = check else {
            return vec![];
        };
        if name.trim().is_empty() || name.len() > 1024 || name.chars().any(char::is_control) {
            return vec![];
        }
        if !name.to_lowercase().contains("codetether") {
            out.insert(name.clone());
        }
    }
    out.into_iter().collect()
}
pub fn settled(required: &[String], checks: &[Object]) -> Option<Object> {
    if required.is_empty() {
        return None;
    }
    let mut out = Object::new();
    for name in required.iter().collect::<BTreeSet<_>>() {
        let mut matches = checks
            .iter()
            .filter(|c| c.get("context") == Some(&Value::String(name.clone())));
        let row = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let Some(Value::String(state)) = row.get("status") else {
            return None;
        };
        if !matches!(state.as_str(), "success" | "failure" | "error" | "warning") {
            return None;
        }
        out.insert(name.clone(), Value::String(state.clone()));
    }
    Some(out)
}
pub fn previously_seen(states: &Object, metadata: &Object) -> bool {
    let Some(Value::Object(context)) = metadata.get("review_context") else {
        return false;
    };
    let Some(Value::Array(checks)) = context.get("ci") else {
        return false;
    };
    states.iter().all(|(name,state)|checks.iter().any(|c|matches!(c,Value::Object(c) if c.get("context")==Some(&Value::String(name.clone())) && c.get("status")==Some(state))))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_policy_disables_retries_and_self_checks_are_excluded() {
        for source in ["", "[]", r#"{"r":[null]}"#, r#"{"r":[" "]}"#] {
            assert!(required(source, "r").is_empty());
        }
        assert_eq!(
            required(
                r#"{"r":["CI","CodeTether / Harvester Review","CI","Build"]}"#,
                "r"
            ),
            vec!["Build", "CI"]
        );
    }
    #[test]
    fn all_required_checks_must_have_settled() {
        let required = vec!["CI".into()];
        for (state, expected) in [
            ("pending", false),
            ("skipped", false),
            ("success", true),
            ("failure", true),
            ("error", true),
            ("warning", true),
        ] {
            let row = Object::from([
                ("context".into(), Value::String("CI".into())),
                ("status".into(), Value::String(state.into())),
            ]);
            assert_eq!(
                settled(&required, std::slice::from_ref(&row)).is_some(),
                expected
            );
            assert!(settled(&required, &[row.clone(), row]).is_none());
        }
    }
}
