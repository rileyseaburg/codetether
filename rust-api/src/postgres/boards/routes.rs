//! Exact board routes; example: `parse_route("/v1/boards") == Some(BoardRoute::Collection)`.
use crate::boards::keys::validate_board_key;
/// Board-only endpoints; ticket and event routes belong to other handlers.
/// ```rust
/// use codetether_api::postgres::boards::routes::{parse_route, BoardRoute};
/// assert_eq!(parse_route("/v1/boards"), Some(BoardRoute::Collection));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardRoute {
    /// Collection; example: `/v1/boards`.
    Collection,
    /// Single board; example: `/v1/boards/ENG`.
    Detail(String),
    /// Workflow columns; example: `/v1/boards/ENG/columns`.
    Columns(String),
}
/// Match an exact route, rejecting encoded separators and other subresources.
/// Example: `assert!(parse_route("/v1/boards/ENG/tickets").is_none());`.
pub fn parse_route(path: &str) -> Option<BoardRoute> {
    if path == "/v1/boards" { return Some(BoardRoute::Collection); }
    let tail = path.strip_prefix("/v1/boards/")?;
    let (id, columns) = tail.strip_suffix("/columns").map_or((tail, false), |id| (id, true));
    if !super::auth::is_uuid(id) && !validate_board_key(&id.to_ascii_uppercase()) { return None; }
    Some(if columns { BoardRoute::Columns(id.into()) } else { BoardRoute::Detail(id.into()) })
}