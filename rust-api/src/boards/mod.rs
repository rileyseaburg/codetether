//! Pure deterministic Agent Work Board domain model (no I/O, clock, or network).
//!
//! ```rust
//! use codetether_api::boards::{ClaimRole, WorkflowCategory};
//! use codetether_api::boards::keys::format_ticket_key;
//! assert!(WorkflowCategory::Ready.is_claimable_for(ClaimRole::Implement));
//! assert_eq!(format_ticket_key("DEV", 1).as_deref(), Some("DEV-1"));
//! ```
pub mod automation;
pub mod category;
pub mod guardrails;
pub mod keys;
pub mod rank;
pub mod transitions;
pub mod types;

pub use category::WorkflowCategory;
pub use types::{ClaimRole, ForgejoSyncMode, Priority, RelationType, TicketType};
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_guardrails;