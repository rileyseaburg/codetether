//! Deterministic projections of decoded Forgejo webhook JSON objects.
//! ```rust
//! use codetether_api::{forgejo::board_projection::parse::parse_pr_event, json::Object};
//! assert!(parse_pr_event(&Object::new()).is_none());
//! ```
use super::{PrProjection, ReviewProjection, StatusProjection};
use crate::{boards::automation::TriggerEvent as T, forgejo::board_correlation::{extract_echo_marker, extract_ticket_refs}, json::{Object, Value}};
fn object<'a>(p: &'a Object, key: &str) -> Option<&'a Object> {
    match p.get(key)? { Value::Object(v) => Some(v), _ => None }
}
fn text<'a>(p: &'a Object, key: &str) -> Option<&'a str> {
    match p.get(key)? { Value::String(v) => Some(v), _ => None }
}
fn number(p: &Object) -> Option<u64> {
    let Value::Number(v) = p.get("number")? else { return None; };
    v.as_str().parse::<u64>().ok().filter(|n| *n > 0)
}
fn flag(p: &Object, key: &str) -> bool { matches!(p.get(key), Some(Value::Bool(true))) }
fn repository(p: &Object) -> Option<String> {
    let name = text(object(p, "repository")?, "full_name")?;
    (!name.trim().is_empty() && !name.chars().any(char::is_control)).then(|| name.into())
}
fn sha(s: &str) -> Option<String> {
    (matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}
/// Parse a PR snapshot, rejecting invalid identity, branch, or head SHA.
/// ```rust
/// use codetether_api::{forgejo::board_projection::parse_pr_event, json::Object};
/// assert_eq!(parse_pr_event(&Object::new()), None);
/// ```
pub fn parse_pr_event(payload: &Object) -> Option<PrProjection> {
    let p = object(payload, "pull_request")?; let head = object(p, "head")?;
    let branch = text(head, "ref")?;
    if branch.trim().is_empty() || branch.chars().any(char::is_control) { return None; }
    let action = text(payload, "action")?; let merged = flag(p, "merged");
    let is_draft = flag(p, "draft") || flag(p, "work_in_progress");
    let closed = action == "closed" || text(p, "state") == Some("closed");
    let remote_state = if merged { "merged" } else if closed { "closed" } else if is_draft { "draft" } else { "open" };
    let trigger = match action {
        "opened" | "reopened" | "synchronize" | "synchronized" => Some(T::ForgejoPrOpened),
        "ready_for_review" => Some(T::ForgejoPrReadyForReview),
        "closed" => Some(if merged { T::ForgejoPrMerged } else { T::ForgejoPrClosed }), _ => None,
    };
    Some(PrProjection { repository: repository(payload)?, pr_number: number(p)?, branch: branch.into(),
        head_sha: sha(text(head, "sha")?)?, remote_state, is_draft, trigger,
        merge_commit_sha: text(p, "merge_commit_sha").map(String::from),
        refs: extract_ticket_refs(branch, text(p, "title").unwrap_or(""), text(p, "body").unwrap_or("")) })
}
/// Parse a review, retaining its body and marking bot echoes without side effects.
/// ```rust
/// use codetether_api::{forgejo::board_projection::parse_review_event, json::Object};
/// assert_eq!(parse_review_event(&Object::new()), None);
/// ```
pub fn parse_review_event(payload: &Object) -> Option<ReviewProjection> {
    let r = object(payload, "review")?;
    let state = text(r, "state").or_else(|| text(r, "type"))?.to_ascii_uppercase();
    let (verdict, trigger) = match state.as_str() {
        "APPROVED" => ("approved", Some(T::ForgejoReviewApproved)),
        "REQUEST_CHANGES" | "CHANGES_REQUESTED" => ("changes_requested", Some(T::ForgejoReviewChangesRequested)),
        _ => ("pending", None),
    };
    let body = text(r, "body").unwrap_or("");
    Some(ReviewProjection { repository: repository(payload)?, pr_number: number(object(payload, "pull_request")?)?,
        verdict, trigger, summary: body.into(), is_echo: extract_echo_marker(body).is_some() })
}
/// Parse a known CI state and validated commit SHA; unknown states are rejected.
/// ```rust
/// use codetether_api::{forgejo::board_projection::parse_status_event, json::Object};
/// assert_eq!(parse_status_event(&Object::new()), None);
/// ```
pub fn parse_status_event(payload: &Object) -> Option<StatusProjection> {
    let (ci_state, trigger) = match text(payload, "state")? {
        "pending" => ("pending", None), "success" => ("success", Some(T::ForgejoCiPassed)),
        "failure" => ("failure", Some(T::ForgejoCiFailed)), "error" => ("error", Some(T::ForgejoCiFailed)),
        _ => return None,
    };
    Some(StatusProjection { repository: repository(payload)?, head_sha: sha(text(payload, "sha")?)?,
        ci_state, context: text(payload, "context").unwrap_or("").into(), trigger })
}