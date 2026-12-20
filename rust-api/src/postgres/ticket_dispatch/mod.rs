//! Dispatch board tickets into durable workspace tasks.
//! Example: `use codetether_api::postgres::ticket_dispatch::repo;`
/// HTTP endpoint; example: `ticket_dispatch::http::recognizes("/v1/tickets/ENG-1/dispatch")`.
pub mod http;
/// Board prompt kickoff; example: `ticket_dispatch::prompt_http::recognizes("/v1/boards/ENG/prompt")`.
pub mod prompt_http;
/// Transactional task creation; example: `ticket_dispatch::repo::Dispatched`.
pub mod repo;
#[cfg(test)]
mod tests;