//! Parse canonical, deduplicated ticket references without external effects.
//! Example: `extract_ticket_refs("", "Fixes #2", "")` yields `[TicketRef::IssueNumber(2)]`.
use super::{canonical_uuid, TicketRef};
use crate::boards::keys::{format_ticket_key, parse_ticket_key};
use std::collections::BTreeSet;

/// Extract a sorted set of branch, ticket-trailer, UUID and closure references.
/// Example: `extract_ticket_refs("", "Fixes #2", "")` yields `[TicketRef::IssueNumber(2)]`.
pub fn extract_ticket_refs(branch: &str, title: &str, body: &str) -> Vec<TicketRef> {
    let mut refs = BTreeSet::new();
    if !branch.chars().any(char::is_control) {
        if let Some(key) = branch.strip_prefix("codetether/ticket-").and_then(canonical_key) {
            refs.insert(TicketRef::TicketKey(key));
        }
    }
    for line in title.lines().chain(body.lines()) {
        // Check before trimming so trailing control characters are not concealed.
        if line.chars().any(char::is_control) { continue; }
        let line = line.trim();
        if let Some((header, value)) = line.split_once(':') {
            let value = value.trim();
            if header.eq_ignore_ascii_case("Ticket") {
                if let Some(key) = canonical_key(value) { refs.insert(TicketRef::TicketKey(key)); }
            } else if header.eq_ignore_ascii_case("CodeTether-Ticket-ID") {
                if let Some(uuid) = canonical_uuid(value) { refs.insert(TicketRef::TicketUuid(uuid)); }
            }
        }
        if let Some((verb, tail)) = line.split_once(char::is_whitespace) {
            if ["Closes", "Fixes", "Resolves"].iter().any(|v| verb.eq_ignore_ascii_case(v)) {
                if let Some(digits) = tail.trim_start().strip_prefix('#') {
                    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                        if let Ok(n) = digits.parse::<u64>() {
                            if n > 0 { refs.insert(TicketRef::IssueNumber(n)); }
                        }
                    }
                }
            }
        }
    }
    refs.into_iter().collect()
}
fn canonical_key(value: &str) -> Option<String> {
    let uppercase = value.to_ascii_uppercase();
    let (board, number) = parse_ticket_key(&uppercase)?;
    format_ticket_key(board, number)
}