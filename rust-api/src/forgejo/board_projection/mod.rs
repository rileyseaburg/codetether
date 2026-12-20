//! Pure Forgejo webhook projections; callers authorize and persist separately.
//! ```rust
//! use codetether_api::forgejo::board_projection::{parse_slash_command, SlashCommand};
//! assert_eq!(parse_slash_command("/ct claim"), Some(SlashCommand::Claim));
//! ```
pub mod commands;
pub mod parse;
#[cfg(test)]
mod tests;
use crate::{boards::automation::TriggerEvent, forgejo::board_correlation::TicketRef};
pub use commands::{SlashCommand, parse_slash_command};
pub use parse::{parse_pr_event, parse_review_event, parse_status_event};

/// A PR snapshot and optional automation trigger.
/// ```rust
/// use codetether_api::forgejo::board_projection::PrProjection;
/// let p = PrProjection { repository: "team/repo".into(), pr_number: 1,
///     branch: "topic".into(), head_sha: "a".repeat(40), remote_state: "open",
///     is_draft: false, merge_commit_sha: None, trigger: None, refs: vec![] };
/// assert_eq!(p.pr_number, 1);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrProjection {
    pub repository: String,
    pub pr_number: u64,
    pub branch: String,
    pub head_sha: String,
    pub remote_state: &'static str,
    pub is_draft: bool,
    pub merge_commit_sha: Option<String>,
    pub trigger: Option<TriggerEvent>,
    pub refs: Vec<TicketRef>,
}
/// A review verdict; echo reviews are marked for caller-side suppression.
/// ```rust
/// use codetether_api::forgejo::board_projection::ReviewProjection;
/// let r = ReviewProjection { repository: "team/repo".into(), pr_number: 1,
///     verdict: "pending", trigger: None, summary: String::new(), is_echo: false };
/// assert!(!r.is_echo);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewProjection {
    pub repository: String,
    pub pr_number: u64,
    pub verdict: &'static str,
    pub trigger: Option<TriggerEvent>,
    pub summary: String,
    pub is_echo: bool,
}
/// A commit status with its CI automation trigger.
/// ```rust
/// use codetether_api::forgejo::board_projection::StatusProjection;
/// let s = StatusProjection { repository: "team/repo".into(), head_sha: "a".repeat(40),
///     ci_state: "pending", context: "ci".into(), trigger: None };
/// assert_eq!(s.ci_state, "pending");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusProjection {
    pub repository: String, pub head_sha: String, pub ci_state: &'static str,
    pub context: String, pub trigger: Option<TriggerEvent>,
}