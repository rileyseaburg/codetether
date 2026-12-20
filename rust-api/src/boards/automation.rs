//! Ordered, deterministic automation planning without external effects.
//! ```rust
//! assert!(codetether_api::boards::automation::TriggerEvent::parse("ticket.created").is_some());
//! ```
use super::WorkflowCategory;
macro_rules! triggers {
    ($($variant:ident => $wire:literal),+ $(,)?) => {
        /// Events accepted by the board automation trigger contract.
        /// ```rust
        /// use codetether_api::boards::automation::TriggerEvent;
        /// assert_eq!(TriggerEvent::TicketCreated.as_str(), "ticket.created");
        /// ```
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum TriggerEvent { $(#[doc = concat!("Wire spelling: `", $wire, "`.")] $variant),+ }
        impl TriggerEvent {
            /// Parse an exact event name; no aliases or normalization.
            /// ```rust
            /// assert!(codetether_api::boards::automation::TriggerEvent::parse("unknown").is_none());
            /// ```
            pub fn parse(value: &str) -> Option<Self> {
                match value { $($wire => Some(Self::$variant),)+ _ => None }
            }
            /// Return the stable event name used by SQL triggers.
            /// ```rust
            /// assert_eq!(codetether_api::boards::automation::TriggerEvent::ForgejoPrMerged.as_str(), "forgejo.pr_merged");
            /// ```
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $wire),+ } }
        }
    };
}
triggers! {
    TicketCreated => "ticket.created", TicketUnblocked => "ticket.unblocked",
    TicketHandedOff => "ticket.handed_off", ForgejoIssueOpened => "forgejo.issue_opened",
    ForgejoPrOpened => "forgejo.pr_opened", ForgejoPrReadyForReview => "forgejo.pr_ready_for_review",
    ForgejoCiPassed => "forgejo.ci_passed", ForgejoCiFailed => "forgejo.ci_failed",
    ForgejoReviewApproved => "forgejo.review_approved", ForgejoReviewChangesRequested => "forgejo.review_changes_requested",
    ForgejoPrMerged => "forgejo.pr_merged", ForgejoPrClosed => "forgejo.pr_closed",
}
/// An action plan entry; evaluation does not execute these effects.
/// ```rust
/// use codetether_api::boards::automation::AutomationAction;
/// assert_eq!(AutomationAction::ClearClaim, AutomationAction::ClearClaim);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationAction {
    #[doc = "Request a category move."] MoveToCategory(WorkflowCategory),
    #[doc = "Enqueue review work."] EnqueueReview,
    #[doc = "Request evaluation of the merge gate."] AttemptMergeGate,
    #[doc = "Release dependent tickets."] UnblockDependents,
    #[doc = "Remove the current claim."] ClearClaim,
}
/// A configured trigger, draft policy, and ordered action list.
/// ```rust
/// use codetether_api::boards::automation::{AutomationRule, TriggerEvent};
/// let rule = AutomationRule { trigger: TriggerEvent::TicketCreated, enabled: true, require_non_draft: false, actions: vec![] };
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationRule { #[doc = "Event to match."] pub trigger: TriggerEvent, #[doc = "Whether this rule is active."] pub enabled: bool, #[doc = "Reject draft events when true."] pub require_non_draft: bool, #[doc = "Actions in execution order."] pub actions: Vec<AutomationAction> }
/// Immutable facts associated with an incoming event.
/// ```rust
/// use codetether_api::boards::automation::{EventContext, TriggerEvent};
/// let ctx = EventContext { trigger: TriggerEvent::TicketCreated, is_draft: false };
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventContext { #[doc = "Incoming event name."] pub trigger: TriggerEvent, #[doc = "Whether the source is a draft."] pub is_draft: bool }
/// Concatenate eligible actions in rule order, retaining duplicates and action order.
/// ```rust
/// use codetether_api::boards::automation::{evaluate_rules, EventContext, TriggerEvent};
/// assert!(evaluate_rules(&[], &EventContext { trigger: TriggerEvent::TicketCreated, is_draft: false }).is_empty());
/// ```
pub fn evaluate_rules(rules: &[AutomationRule], ctx: &EventContext) -> Vec<AutomationAction> {
    rules.iter().filter(|rule| rule.enabled && rule.trigger == ctx.trigger && (!rule.require_non_draft || !ctx.is_draft))
        .flat_map(|rule| rule.actions.iter().cloned()).collect()
}