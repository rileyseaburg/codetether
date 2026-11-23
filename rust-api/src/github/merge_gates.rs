//! Pure merge evidence gates. These do not authorize or perform a merge.
//! Callers must bind every snapshot to the admitted repository and current head.
use crate::json::{Object, Value};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Squash,
    Rebase,
    Merge,
}
impl Method {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Squash => "squash",
            Self::Rebase => "rebase",
            Self::Merge => "merge",
        }
    }
}
pub fn method(repo: &Object, requested: Option<&str>) -> Option<Method> {
    let enabled = |key| repo.get(key) == Some(&Value::Bool(true));
    let choices = [
        (Method::Squash, "allow_squash_merge"),
        (Method::Rebase, "allow_rebase_merge"),
        (Method::Merge, "allow_merge_commit"),
    ];
    choices.into_iter().find_map(|(method, key)| {
        (requested.is_none_or(|r| r == method.as_str()) && enabled(key)).then_some(method)
    })
}
fn text<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn object<'a>(o: &'a Object, key: &str) -> Option<&'a Object> {
    match o.get(key) {
        Some(Value::Object(v)) => Some(v),
        _ => None,
    }
}
fn array<'a>(o: &'a Object, key: &str) -> Option<&'a [Value]> {
    match o.get(key) {
        Some(Value::Array(v)) => Some(v),
        _ => None,
    }
}
/// Evaluate the pullRequest object returned by the feedback GraphQL query.
pub fn feedback(pr: &Object) -> Vec<String> {
    let mut blockers = Vec::new();
    if text(pr, "state") != Some("OPEN") {
        blockers.push("PR is not open".into());
    }
    if pr.get("isDraft") != Some(&Value::Bool(false)) {
        blockers.push("PR is draft or draft status is missing".into());
    }
    match pr.get("reviewDecision") {
        Some(Value::Null) => {}
        Some(Value::String(s)) if s == "APPROVED" || s == "REVIEW_REQUIRED" => {}
        Some(Value::String(s)) if s == "CHANGES_REQUESTED" => {
            blockers.push("GitHub reviews request changes".into())
        }
        _ => blockers.push("Review decision is missing or invalid".into()),
    }
    let Some(threads) = object(pr, "reviewThreads") else {
        blockers.push("Review threads are missing".into());
        return blockers;
    };
    if object(threads, "pageInfo").and_then(|p| p.get("hasNextPage")) != Some(&Value::Bool(false)) {
        blockers.push("Review thread scan is incomplete".into());
    }
    let Some(nodes) = array(threads, "nodes") else {
        blockers.push("Review threads are invalid".into());
        return blockers;
    };
    for (index, thread) in nodes.iter().enumerate() {
        let Value::Object(thread) = thread else {
            blockers.push(format!("Review thread {} is invalid", index + 1));
            continue;
        };
        let resolved = thread.get("isResolved");
        let outdated = thread.get("isOutdated");
        if !matches!(resolved, Some(Value::Bool(_))) || !matches!(outdated, Some(Value::Bool(_))) {
            blockers.push(format!("Review thread {} is incomplete", index + 1));
        } else if resolved != Some(&Value::Bool(true)) && outdated != Some(&Value::Bool(true)) {
            blockers.push(format!("Review thread {} is unresolved", index + 1));
        }
    }
    blockers
}
/// `statuses` and `runs` must be complete snapshots of the latest result per
/// context/check, fetched for this exact commit. Empty CI retains legacy policy.
pub fn checks(head: &str, statuses: &[Value], runs: &[Value], complete: bool) -> Vec<String> {
    let mut blockers = Vec::new();
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        blockers.push("Expected commit is invalid".into());
    }
    if !complete {
        blockers.push("Status/check scan is incomplete".into());
    }
    for (index, status) in statuses.iter().enumerate() {
        let Value::Object(status) = status else {
            blockers.push(format!("Commit status {} is invalid", index + 1));
            continue;
        };
        if text(status, "context").is_none_or(|s| s.trim().is_empty()) {
            blockers.push(format!("Commit status {} has no context", index + 1));
        }
        if text(status, "state") != Some("success") {
            blockers.push(format!("Commit status {} is not successful", index + 1));
        }
    }
    for (index, run) in runs.iter().enumerate() {
        let Value::Object(run) = run else {
            blockers.push(format!("Check run {} is invalid", index + 1));
            continue;
        };
        if text(run, "name").is_none_or(|s| s.trim().is_empty()) {
            blockers.push(format!("Check run {} has no name", index + 1));
        }
        if text(run, "head_sha").is_none_or(|s| !s.eq_ignore_ascii_case(head)) {
            blockers.push(format!("Check run {} belongs to another commit", index + 1));
        }
        if text(run, "status") != Some("completed") {
            blockers.push(format!("Check run {} is not complete", index + 1));
        } else if !matches!(
            text(run, "conclusion"),
            Some("success" | "neutral" | "skipped")
        ) {
            blockers.push(format!("Check run {} did not pass", index + 1));
        }
    }
    blockers
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    fn obj(s: &str) -> Object {
        let Value::Object(o) = json::parse(s).unwrap() else {
            panic!()
        };
        o
    }
    fn feedback_fixture() -> Object {
        obj(
            r#"{"state":"OPEN","isDraft":false,"reviewDecision":null,"reviewThreads":{"pageInfo":{"hasNextPage":false},"nodes":[{"isResolved":true,"isOutdated":false},{"isResolved":false,"isOutdated":true}]}}"#,
        )
    }
    #[test]
    fn feedback_requires_complete_resolved_evidence() {
        let pr = feedback_fixture();
        assert!(feedback(&pr).is_empty());
        for (key, value) in [
            ("state", Value::String("CLOSED".into())),
            ("isDraft", Value::Bool(true)),
            ("reviewDecision", Value::String("CHANGES_REQUESTED".into())),
            ("reviewThreads", Value::Null),
        ] {
            let mut changed = pr.clone();
            changed.insert(key.into(), value);
            assert!(!feedback(&changed).is_empty());
        }
        for key in ["state", "isDraft", "reviewDecision", "reviewThreads"] {
            let mut changed = pr.clone();
            changed.remove(key);
            assert!(!feedback(&changed).is_empty());
        }
        let unresolved = json::encode(&Value::Object(pr.clone()))
            .replace("\"isResolved\":true", "\"isResolved\":false");
        assert!(
            feedback(&obj(&unresolved))
                .iter()
                .any(|b| b.contains("unresolved"))
        );
        let incomplete = json::encode(&Value::Object(pr))
            .replace("\"hasNextPage\":false", "\"hasNextPage\":true");
        assert!(!feedback(&obj(&incomplete)).is_empty());
        assert!(
            !feedback(&obj(
                &incomplete.replace("\"isResolved\":true", "\"isResolved\":false")
            ))
            .is_empty()
        );
    }
    #[test]
    fn checks_require_current_head_and_completed_passing_results() {
        let head = "a".repeat(40);
        let statuses = vec![Value::Object(obj(r#"{"context":"ci","state":"success"}"#))];
        let run = obj(&format!(
            r#"{{"name":"tests","head_sha":"{head}","status":"completed","conclusion":"success"}}"#
        ));
        assert!(checks(&head, &statuses, &[Value::Object(run.clone())], true).is_empty());
        for conclusion in ["neutral", "skipped"] {
            let mut r = run.clone();
            r.insert("conclusion".into(), Value::String(conclusion.into()));
            assert!(checks(&head, &statuses, &[Value::Object(r)], true).is_empty());
        }
        for (key, value) in [
            ("head_sha", Value::String("b".repeat(40))),
            ("status", Value::String("in_progress".into())),
            ("conclusion", Value::String("failure".into())),
            ("conclusion", Value::Null),
        ] {
            let mut r = run.clone();
            r.insert(key.into(), value);
            assert!(!checks(&head, &statuses, &[Value::Object(r)], true).is_empty());
        }
        assert!(!checks(&head, &statuses, &[], false).is_empty());
        assert!(
            !checks(
                &head,
                &[Value::Object(obj(r#"{"context":"ci","state":"pending"}"#))],
                &[],
                true
            )
            .is_empty()
        );
        assert!(!checks(&head, &[Value::Null], &[Value::Null], true).is_empty());
        assert!(checks(&head, &[], &[], true).is_empty());
    }
    #[test]
    fn chooses_only_explicitly_enabled_methods() {
        let repo = obj(
            r#"{"allow_squash_merge":true,"allow_rebase_merge":true,"allow_merge_commit":false}"#,
        );
        assert_eq!(method(&repo, None), Some(Method::Squash));
        assert_eq!(method(&repo, Some("rebase")), Some(Method::Rebase));
        assert_eq!(method(&repo, Some("merge")), None);
        assert_eq!(method(&repo, Some("invalid")), None);
        assert_eq!(method(&Object::new(), None), None);
    }
}
