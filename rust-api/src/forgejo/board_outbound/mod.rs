//! Pure outbound board synchronization; no remote writes or merge authorization.
//! Example: `assert_eq!(decide_pr_action("ENG-42", Some(7)), Some(PrAction::ReuseExisting(7)));`
use crate::forgejo::{
    board_correlation::{branch_for_ticket, format_echo_marker, format_pr_trailers},
    merge_gate::{self, Evidence, Plan},
};

/// Retry-safe PR decision; example: `let action = PrAction::ReuseExisting(7);`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrAction {
    /// Reuse an open PR; example: `PrAction::ReuseExisting(7)`.
    ReuseExisting(u64),
    /// Create a canonical branch; example: `PrAction::CreateBranch("codetether/ticket-eng-42".into())`.
    CreateBranch(String),
}

/// Reuse a positive PR number before validating the ticket, otherwise plan its branch.
/// Example: `assert_eq!(decide_pr_action("bad", Some(7)), Some(PrAction::ReuseExisting(7)));`
pub fn decide_pr_action(ticket_key: &str, existing_open_pr: Option<u64>) -> Option<PrAction> {
    if let Some(number) = existing_open_pr.filter(|number| *number > 0) {
        return Some(PrAction::ReuseExisting(number));
    }
    branch_for_ticket(ticket_key).map(PrAction::CreateBranch)
}

/// Preserve valid comment text and append its echo-suppression marker.
/// Example: `assert_eq!(format_mirrored_comment("e1", "Hi").as_deref(), Some("Hi\n\n<!-- codetether-event:e1 -->"));`
pub fn format_mirrored_comment(event_id: &str, body: &str) -> Option<String> {
    if body.len() > 60_000 || body.contains('\0')
        || !body.chars().any(|c| !c.is_whitespace() && !c.is_control()) {
        return None;
    }
    Some(format!("{body}\n\n{}", format_echo_marker(event_id)?))
}

/// Join a trimmed summary and canonical trailers; an empty summary yields just trailers.
/// Example: `assert!(format_ticket_pr_body("Summary", "bad", "bad", None).is_none());`
pub fn format_ticket_pr_body(
    summary: &str, ticket_key: &str, ticket_uuid: &str, issue_number: Option<u64>,
) -> Option<String> {
    let trailers = format_pr_trailers(ticket_key, ticket_uuid, issue_number)?;
    let summary = summary.trim();
    Some(if summary.is_empty() { trailers } else { format!("{summary}\n\n{trailers}") })
}

/// Require board opt-in, then delegate eligibility unchanged; this does not authorize a merge.
/// Example with empty evidence (rejected even before evidence evaluation):
/// `let o = crate::json::Object::new();`
/// `let e = Evidence { repository: "", number: 0, issue: 0, native_task: 0, pr: &o, repository_settings: &o, native_request: &o, checks: &[], reviews: &[], native_owner: false };`
/// `assert_eq!(evaluate_board_merge_gate(false, &e, &[]), Err("board-auto-merge-disabled"));`
pub fn evaluate_board_merge_gate(
    auto_merge_enabled: bool, evidence: &Evidence<'_>, required_checks: &[String],
) -> Result<Plan, &'static str> {
    if !auto_merge_enabled {
        return Err("board-auto-merge-disabled");
    }
    merge_gate::evaluate(evidence, required_checks)
}

#[cfg(test)]
mod tests;