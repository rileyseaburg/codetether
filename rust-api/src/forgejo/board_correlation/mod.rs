//! Deterministic Forgejo ticket correlation and echo suppression.
//! Example: `branch_for_ticket("ENG-42")` yields `Some("codetether/ticket-eng-42".into())`.
mod parser;
pub use parser::extract_ticket_refs;
use crate::boards::keys::parse_ticket_key;

/// A canonical correlation signal, ordered by variant then value.
/// Example: `TicketRef::IssueNumber(1) < TicketRef::IssueNumber(2)` is true.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TicketRef {
    /// Uppercase key, e.g. `TicketRef::TicketKey("ENG-42".into())`.
    TicketKey(String),
    /// Lowercase UUID, e.g. `TicketRef::TicketUuid("550e8400-e29b-41d4-a716-446655440000".into())`.
    TicketUuid(String),
    /// Positive issue number, e.g. `TicketRef::IssueNumber(108)`.
    IssueNumber(u64),
}
/// Format a canonical key's branch; `branch_for_ticket("ENG-42")` returns `Some("codetether/ticket-eng-42".into())`.
pub fn branch_for_ticket(ticket_key: &str) -> Option<String> {
    parse_ticket_key(ticket_key)?;
    Some(format!("codetether/ticket-{}", ticket_key.to_ascii_lowercase()))
}
/// Format trailers; `format_pr_trailers("bad", "bad", None)` returns `None`.
pub fn format_pr_trailers(ticket_key: &str, ticket_uuid: &str, issue_number: Option<u64>) -> Option<String> {
    parse_ticket_key(ticket_key)?;
    let uuid = canonical_uuid(ticket_uuid)?;
    let mut text = format!("Ticket: {ticket_key}\nCodeTether-Ticket-ID: {uuid}");
    if let Some(n) = issue_number {
        if n == 0 { return None; }
        text.push_str(&format!("\nCloses #{n}"));
    }
    Some(text)
}
/// Format a safe marker; `format_echo_marker("e1")` returns `Some("<!-- codetether-event:e1 -->".into())`.
/// Preserves surrounding whitespace in IDs; extraction normalizes it by trimming.
pub fn format_echo_marker(event_id: &str) -> Option<String> {
    valid_event_id(event_id).then(|| format!("<!-- codetether-event:{event_id} -->"))
}
/// Find a valid marker; `extract_echo_marker("<!-- codetether-event:e1 -->")` returns `Some("e1".into())`.
pub fn extract_echo_marker(body: &str) -> Option<String> {
    let prefix = "<!-- codetether-event:";
    let mut rest = body;
    while let Some(start) = rest.find(prefix) {
        rest = &rest[start + prefix.len()..];
        let Some(end) = rest.find("-->") else { break; };
        let raw = &rest[..end];
        if raw.ends_with(' ') && !raw.chars().any(char::is_control) && valid_event_id(raw.trim()) {
            return Some(raw.trim().to_string());
        }
    }
    None
}
fn valid_event_id(id: &str) -> bool {
    !id.trim().is_empty() && id.chars().count() <= 128
        && !id.chars().any(char::is_control) && !id.contains("-->")
}
fn canonical_uuid(value: &str) -> Option<String> {
    (value.len() == 36 && value.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
    })).then(|| value.to_ascii_lowercase())
}

#[cfg(test)]
mod tests;