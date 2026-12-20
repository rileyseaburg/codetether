//! Exact routes; Wave 2 subresources are deliberately unclaimed.
//! Examples assume the separately owned PostgreSQL module-registration step.
//! Example: `assert!(codetether_api::postgres::tickets::routes::parse_route("/v1/tickets/AB-1/claim").is_none());`
/// A supported resource. Example: `let r = codetether_api::postgres::tickets::routes::TicketRoute::Detail("AB-1".into());`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TicketRoute {
    /// Board collection. Example: `codetether_api::postgres::tickets::routes::TicketRoute::BoardTickets("AB".into())`.
    BoardTickets(String),
    /// Ticket detail. Example: `codetether_api::postgres::tickets::routes::TicketRoute::Detail("AB-1".into())`.
    Detail(String),
    /// Workflow move. Example: `codetether_api::postgres::tickets::routes::TicketRoute::Transition("AB-1".into())`.
    Transition(String),
    /// Incoming edges. Example: `codetether_api::postgres::tickets::routes::TicketRoute::Dependencies("AB-1".into())`.
    Dependencies(String),
    /// Incoming source. Example: `codetether_api::postgres::tickets::routes::TicketRoute::DependencyItem("AB-1".into(), "AB-2".into())`.
    DependencyItem(String, String),
    /// Comments. Example: `codetether_api::postgres::tickets::routes::TicketRoute::Comments("AB-1".into())`.
    Comments(String),
}
/// Parse exact paths, rejecting unsafe identifiers and reserved resources.
/// ```rust
/// use codetether_api::postgres::tickets::routes::{parse_route, TicketRoute};
/// assert_eq!(parse_route("/v1/tickets/AB-1"), Some(TicketRoute::Detail("AB-1".into())));
/// ```
pub fn parse_route(path: &str) -> Option<TicketRoute> {
    let p: Vec<_> = path.split('/').collect();
    let segment = |s: &str| {
        let decoded = crate::conversations::session_listing_http::decode(s)?;
        (!decoded.is_empty() && decoded.len() <= 1024 && decoded.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then_some(decoded)
    };
    match p.as_slice() {
        ["", "v1", "boards", board, "tickets"] => Some(TicketRoute::BoardTickets(segment(board)?)),
        ["", "v1", "tickets", id] => Some(TicketRoute::Detail(segment(id)?)),
        ["", "v1", "tickets", id, "transition"] => Some(TicketRoute::Transition(segment(id)?)),
        ["", "v1", "tickets", id, "dependencies"] => Some(TicketRoute::Dependencies(segment(id)?)),
        ["", "v1", "tickets", id, "dependencies", dep] => Some(TicketRoute::DependencyItem(segment(id)?, segment(dep)?)),
        ["", "v1", "tickets", id, "comments"] => Some(TicketRoute::Comments(segment(id)?)),
        _ => None,
    }
}