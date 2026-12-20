//! Workflow categories and role eligibility.
//! ```rust
//! use codetether_api::boards::WorkflowCategory;
//! assert!(!WorkflowCategory::Ready.is_terminal());
//! ```
use crate::boards::types::ClaimRole;

/// Stable workflow categories, independent of board column names.
/// ```rust
/// use codetether_api::boards::WorkflowCategory;
/// assert_eq!(WorkflowCategory::parse("done"), Some(WorkflowCategory::Done));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkflowCategory {
    /// Work not yet prepared.
    Backlog,
    /// Work ready for execution.
    Ready,
    /// Active implementation.
    InProgress,
    /// Work awaiting review or verification.
    InReview,
    /// Review feedback needs action.
    ChangesRequested,
    /// Work waiting on dependencies.
    Blocked,
    /// Successfully finished work.
    Done,
    /// Intentionally stopped work.
    Cancelled,
}
impl WorkflowCategory {
    /// Parse an exact lowercase wire value.
    /// ```rust
    /// assert!(codetether_api::boards::WorkflowCategory::parse("Ready").is_none());
    /// ```
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Backlog, Self::Ready, Self::InProgress, Self::InReview,
            Self::ChangesRequested, Self::Blocked, Self::Done, Self::Cancelled]
            .into_iter().find(|category| category.as_str() == value)
    }
    /// Return the stable wire spelling.
    /// ```rust
    /// assert_eq!(codetether_api::boards::WorkflowCategory::InProgress.as_str(), "in_progress");
    /// ```
    pub fn as_str(self) -> &'static str {
        match self { Self::Backlog => "backlog", Self::Ready => "ready",
            Self::InProgress => "in_progress", Self::InReview => "in_review",
            Self::ChangesRequested => "changes_requested", Self::Blocked => "blocked",
            Self::Done => "done", Self::Cancelled => "cancelled" }
    }
    /// Whether this category may be claimed for the given role.
    /// ```rust
    /// use codetether_api::boards::{ClaimRole, WorkflowCategory};
    /// assert!(WorkflowCategory::InReview.is_claimable_for(ClaimRole::Review));
    /// ```
    pub fn is_claimable_for(self, role: crate::boards::types::ClaimRole) -> bool {
        match role { ClaimRole::Review | ClaimRole::Verify => matches!(self, Self::InReview),
            ClaimRole::Triage => matches!(self, Self::Backlog | Self::Ready),
            ClaimRole::Prepare | ClaimRole::Implement | ClaimRole::Fix | ClaimRole::Remediate => matches!(self, Self::Ready | Self::ChangesRequested) }
    }
    /// Whether dependent tickets are released by this category.
    /// ```rust
    /// assert!(codetether_api::boards::WorkflowCategory::Cancelled.clears_blockers());
    /// ```
    pub fn clears_blockers(self) -> bool { matches!(self, Self::Done | Self::Cancelled) }
    /// Whether work has reached a terminal category (which can still reopen).
    /// ```rust
    /// assert!(codetether_api::boards::WorkflowCategory::Done.is_terminal());
    /// ```
    pub fn is_terminal(self) -> bool { matches!(self, Self::Done | Self::Cancelled) }
}