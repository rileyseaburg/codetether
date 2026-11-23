//! Pure remote merge eligibility. A plan is NOT authorization to execute it:
//! the caller must also verify the tenant-owned publication and native review
//! receipt, hold the merge lock, and re-observe this evidence before any write.
use crate::json::{self, Object, Value};
use std::collections::{BTreeMap, BTreeSet};

const RETIRED_CHECK: &str = "CodeTether PR Review / CodeTether Review (pull_request_target)";
pub struct Evidence<'a> {
    pub repository: &'a str,
    pub number: u64,
    pub issue: u64,
    pub native_task: u64,
    pub pr: &'a Object,
    pub repository_settings: &'a Object,
    pub native_request: &'a Object,
    /// Complete, commit-bound status scan; never a truncated first page.
    pub checks: &'a [Object],
    /// Complete review scan, with duplicate IDs rejected.
    pub reviews: &'a [Object],
    /// Requires a separately verified native owner approval before execution.
    pub native_owner: bool,
}
#[derive(Debug, PartialEq)]
pub struct Plan {
    pub head: String,
    pub body: Object,
}

/// Unlike retry policy, merge policy retains the CodeTether review check.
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
    let mut names = BTreeSet::new();
    for value in checks {
        let Value::String(name) = value else {
            return vec![];
        };
        if name.trim().is_empty() || name.len() > 1024 || name.chars().any(char::is_control) {
            return vec![];
        }
        names.insert(name.clone());
    }
    names.into_iter().collect()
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
fn number(o: &Object, key: &str) -> Option<u64> {
    match o.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().ok(),
        _ => None,
    }
    .filter(|n| *n > 0 && *n <= i64::MAX as u64)
}
fn sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn evaluate(e: &Evidence<'_>, required: &[String]) -> Result<Plan, &'static str> {
    if required.is_empty()
        || required.len() > 128
        || required
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 1024 || s.chars().any(char::is_control))
    {
        return Err("disabled-or-paused");
    }
    if e.number == 0
        || e.issue == 0
        || e.native_task == 0
        || number(e.pr, "number") != Some(e.number)
    {
        return Err("branch-binding-mismatch");
    }
    if text(e.pr, "state") != Some("open") || e.pr.get("merged") != Some(&Value::Bool(false)) {
        return Err("not-open");
    }
    if !matches!(e.pr.get("draft"), None | Some(Value::Bool(false)))
        || !matches!(
            e.pr.get("work_in_progress"),
            None | Some(Value::Bool(false))
        )
        || ["wip:", "[wip]", "draft:"].iter().any(|prefix| {
            text(e.pr, "title")
                .unwrap_or("")
                .to_lowercase()
                .starts_with(prefix)
        })
    {
        return Err("draft");
    }
    if e.pr.get("mergeable") != Some(&Value::Bool(true)) {
        return Err("not-mergeable");
    }
    let head = object(e.pr, "head").ok_or("branch-binding-mismatch")?;
    let hash = text(head, "sha")
        .filter(|s| sha(s))
        .ok_or("branch-binding-mismatch")?;
    let branch = format!("codetether/issue-{}", e.issue);
    if text(head, "ref") != Some(&branch)
        || object(head, "repo").and_then(|r| text(r, "full_name")) != Some(e.repository)
    {
        return Err("branch-binding-mismatch");
    }
    if text(e.repository_settings, "full_name") != Some(e.repository) {
        return Err("repository-binding-mismatch");
    }
    let default = text(e.repository_settings, "default_branch")
        .filter(|s| !s.is_empty())
        .ok_or("unexpected-target")?;
    if object(e.pr, "base").and_then(|b| text(b, "ref")) != Some(default) {
        return Err("unexpected-target");
    }
    if e.repository_settings.get("allow_merge_commits") != Some(&Value::Bool(true)) {
        return Err("merge-commits-disabled");
    }
    let mut states = BTreeSet::new();
    for row in e.checks {
        let name = text(row, "context")
            .filter(|s| !s.is_empty())
            .ok_or("checks-not-all-successful")?;
        if e.native_owner && name == RETIRED_CHECK {
            continue;
        }
        if !states.insert(name) || text(row, "status") != Some("success") {
            return Err("checks-not-all-successful");
        }
    }
    if !required.iter().all(|name| states.contains(name.as_str())) {
        return Err("checks-not-all-successful");
    }
    if number(e.native_request, "id") != Some(e.native_task)
        || text(e.native_request, "operation") != Some("fix")
        || !matches!(
            text(e.native_request, "status"),
            Some("pending" | "accepted" | "running" | "completed" | "failed")
        )
    {
        return Err("native-request-not-active");
    }
    if number(e.native_request, "issue_index") != Some(e.issue)
        || text(e.native_request, "branch") != Some(&branch)
    {
        return Err("native-request-mismatch");
    }
    if changes_requested(e.reviews)? {
        return Err("changes-requested");
    }
    Ok(Plan {
        head: hash.into(),
        body: Object::from([
            ("Do".into(), Value::String("merge".into())),
            ("head_commit_id".into(), Value::String(hash.into())),
            ("force_merge".into(), Value::Bool(false)),
            ("merge_when_checks_succeed".into(), Value::Bool(false)),
            ("delete_branch_after_merge".into(), Value::Bool(false)),
        ]),
    })
}
pub fn changes_requested(reviews: &[Object]) -> Result<bool, &'static str> {
    if reviews.len() > 1000 {
        return Err("review-evidence-truncated");
    }
    let mut ids = BTreeSet::new();
    let mut latest = BTreeMap::<u64, (u64, bool)>::new();
    for review in reviews {
        let id = number(review, "id").ok_or("review-evidence-unavailable")?;
        if !ids.insert(id) {
            return Err("review-pagination-unreliable");
        }
        let state = text(review, "state")
            .ok_or("review-evidence-unavailable")?
            .to_uppercase();
        let blocks = match state.as_str() {
            "COMMENT" | "PENDING" => continue,
            "REQUEST_CHANGES" | "CHANGES_REQUESTED" => true,
            "APPROVED" | "DISMISSED" => false,
            _ => return Err("review-evidence-unavailable"),
        };
        let user = object(review, "user")
            .and_then(|u| number(u, "id"))
            .ok_or("review-evidence-unavailable")?;
        if latest.get(&user).is_none_or(|(old, _)| *old < id) {
            latest.insert(user, (id, blocks));
        }
    }
    Ok(latest.values().any(|(_, blocks)| *blocks))
}
