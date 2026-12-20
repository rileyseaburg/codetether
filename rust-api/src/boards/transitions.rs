//! Pure transition checks; callers handle column identity and persistence.
//! ```rust
//! use codetether_api::boards::transitions::TransitionError;
//! assert_ne!(TransitionError::InvalidTransition, TransitionError::WipLimitExceeded);
//! ```
use super::WorkflowCategory;
/// Facts supplied by the caller for one proposed move.
/// ```rust
/// use codetether_api::boards::{WorkflowCategory as C, transitions::TransitionInput};
/// let input = TransitionInput { from: C::Ready, to: C::InProgress, open_blockers: 0, dest_count: 0, dest_wip_limit: None, allow_override: false };
/// assert_eq!(input.from, C::Ready);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionInput {
    /// Current category.
    pub from: WorkflowCategory,
    /// Requested category.
    pub to: WorkflowCategory,
    /// Dependencies not yet terminal.
    pub open_blockers: usize,
    /// Current destination occupancy, before insertion.
    pub dest_count: usize,
    /// Optional destination work-in-progress limit.
    pub dest_wip_limit: Option<usize>,
    /// Bypass dependency and capacity checks, not terminal-state rules.
    pub allow_override: bool,
}
/// The first violated transition constraint.
/// ```rust
/// use codetether_api::boards::transitions::TransitionError;
/// assert_eq!(TransitionError::BlockedByDependencies, TransitionError::BlockedByDependencies);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionError {
    /// A terminal category may only reopen into backlog or ready.
    InvalidTransition,
    /// Active work cannot start with unresolved dependencies.
    BlockedByDependencies,
    /// Destination occupancy is already at its limit.
    WipLimitExceeded,
}
/// Check a move without changing any state.
/// Same-category moves succeed; callers handle same-category column capacity.
/// ```rust
/// use codetether_api::boards::WorkflowCategory as C;
/// use codetether_api::boards::transitions::{TransitionInput, validate_transition};
/// let input = TransitionInput { from: C::Ready, to: C::InProgress, open_blockers: 0, dest_count: 0, dest_wip_limit: None, allow_override: false };
/// assert_eq!(validate_transition(input), Ok(()));
/// ```
pub fn validate_transition(input: TransitionInput) -> Result<(), TransitionError> {
    if input.from == input.to { return Ok(()); }
    if input.from.is_terminal() && !matches!(input.to, WorkflowCategory::Backlog | WorkflowCategory::Ready) {
        return Err(TransitionError::InvalidTransition);
    }
    if input.to == WorkflowCategory::InProgress && input.open_blockers > 0 && !input.allow_override {
        return Err(TransitionError::BlockedByDependencies);
    }
    if !input.allow_override && input.dest_wip_limit.is_some_and(|limit| input.dest_count >= limit) {
        return Err(TransitionError::WipLimitExceeded);
    }
    Ok(())
}