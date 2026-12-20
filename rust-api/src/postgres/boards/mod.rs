//! Tenant-scoped boards; example: `assert!(!enabled() || enabled());` with a stable environment.
/// Authentication helpers; example: `auth::is_uuid("01234567-89ab-cdef-0123-456789abcdef")`.
pub mod auth;
/// Column storage; example: `columns_repo::list_columns(c, tenant, board_id)?` in a tenant transaction.
pub mod columns_repo;
/// HTTP dispatch; example: `http::recognizes("/v1/boards")`.
pub mod http;
/// Board storage; example: `repo::list_boards(c, tenant, false)?` in a tenant transaction.
pub mod repo;
/// Route parsing; example: `routes::parse_route("/v1/boards")`.
pub mod routes;
#[cfg(test)]
mod tests;

/// Read the opt-in flag; all other values, including an unset variable, disable boards.
/// ```rust
/// let expected = std::env::var("CODETETHER_BOARDS_ENABLED").is_ok_and(|v|
///     matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
/// assert_eq!(codetether_api::postgres::boards::enabled(), expected);
/// ```
pub fn enabled() -> bool { std::env::var("CODETETHER_BOARDS_ENABLED").is_ok_and(|v|
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")) }