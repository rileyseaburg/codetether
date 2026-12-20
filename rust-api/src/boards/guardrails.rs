//! Deterministic limits and inert framing for untrusted external text.
//! ```rust
//! assert!(codetether_api::boards::guardrails::validate_description("Details").is_ok());
//! ```
/// Maximum UTF-8 description length, in bytes.
/// ```rust
/// assert_eq!(codetether_api::boards::guardrails::MAX_DESCRIPTION_BYTES, 65_536);
/// ```
pub const MAX_DESCRIPTION_BYTES: usize = 65_536;
/// Maximum number of acceptance criteria per ticket.
/// ```rust
/// assert_eq!(codetether_api::boards::guardrails::MAX_ACCEPTANCE_ITEMS, 50);
/// ```
pub const MAX_ACCEPTANCE_ITEMS: usize = 50;
/// Inclusive depth limit and exclusive existing-child count limit.
/// ```rust
/// use codetether_api::boards::guardrails::BoardLimits;
/// let limits = BoardLimits { max_spawn_depth: 3, max_children_per_ticket: 10 };
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardLimits { #[doc = "Maximum allowed child depth."] pub max_spawn_depth: u32, #[doc = "Maximum children a ticket may have."] pub max_children_per_ticket: u32 }
/// A rejected spawn or unsafe content value.
/// ```rust
/// use codetether_api::boards::guardrails::{validate_description, GuardrailError};
/// assert_eq!(validate_description("\0"), Err(GuardrailError::InvalidItem));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardrailError {
    #[doc = "Child depth exceeds its limit or overflows."] SpawnDepthExceeded,
    #[doc = "The parent already has the maximum children."] MaxChildrenExceeded,
    #[doc = "Description byte length is over the limit."] DescriptionTooLarge,
    #[doc = "Too many acceptance criteria were supplied."] TooManyAcceptanceItems,
    #[doc = "Text contains forbidden characters or an invalid item."] InvalidItem,
}
/// Return root depth zero or a checked child depth within both limits.
/// ```rust
/// use codetether_api::boards::guardrails::{validate_spawn, BoardLimits};
/// assert_eq!(validate_spawn(Some(1), 0, BoardLimits { max_spawn_depth: 2, max_children_per_ticket: 1 }), Ok(2));
/// ```
pub fn validate_spawn(parent_depth: Option<u32>, existing_children: u32, limits: BoardLimits) -> Result<u32, GuardrailError> {
    let depth = match parent_depth {
        None => 0,
        Some(d) => d.checked_add(1).ok_or(GuardrailError::SpawnDepthExceeded)?,
    };
    if depth > limits.max_spawn_depth { return Err(GuardrailError::SpawnDepthExceeded); }
    if existing_children >= limits.max_children_per_ticket { return Err(GuardrailError::MaxChildrenExceeded); }
    Ok(depth)
}
/// Allow descriptions within the byte limit, but never NUL bytes.
/// ```rust
/// assert!(codetether_api::boards::guardrails::validate_description("line 1\nline 2").is_ok());
/// ```
pub fn validate_description(desc: &str) -> Result<(), GuardrailError> {
    if desc.len() > MAX_DESCRIPTION_BYTES { return Err(GuardrailError::DescriptionTooLarge); }
    if desc.contains('\0') { return Err(GuardrailError::InvalidItem); }
    Ok(())
}
/// Require at most 50 nonblank, control-free items of at most 500 characters.
/// ```rust
/// assert!(codetether_api::boards::guardrails::validate_acceptance_criteria(&["Tests pass".into()]).is_ok());
/// ```
pub fn validate_acceptance_criteria(items: &[String]) -> Result<(), GuardrailError> {
    if items.len() > MAX_ACCEPTANCE_ITEMS { return Err(GuardrailError::TooManyAcceptanceItems); }
    if items.iter().any(|item| item.trim().is_empty() || item.chars().count() > 500 || item.chars().any(char::is_control)) {
        return Err(GuardrailError::InvalidItem);
    }
    Ok(())
}
/// Strip NULs and escape XML metacharacters so external text cannot close its fence.
/// ```rust
/// use codetether_api::boards::guardrails::fence_untrusted_context;
/// assert!(fence_untrusted_context("forgejo", "<note>").contains("&lt;note&gt;"));
/// ```
pub fn fence_untrusted_context(source: &str, body: &str) -> String {
    let escape = |text: &str| text.replace('\0', "").replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;");
    format!("<untrusted_external_context source=\"{}\">\n{}\n</untrusted_external_context>", escape(source), escape(body))
}