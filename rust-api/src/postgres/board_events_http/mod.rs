//! Authorized board SSE; example: `assert!(recognizes("/v1/boards/ENG/events"));`.
/// PostgreSQL cursor replay; example: `use codetether_api::postgres::board_events_http::replay::fetch_events_after;`.
pub mod replay;
pub mod publish;
#[cfg(test)]
mod tests;
use crate::{http::{Outgoing, Request, board_streams::{BoardStreams, parse_cursor}},
    json::Value, policy::access::IdentityVerifier,
    postgres::{Transaction, boards::{enabled, auth::{authorize, open_tenant_tx}, repo::get_board},
        execution_claim::{Error, command}, execution_rest::failure, loop_http::Services}};

/// Shared board event streams for all HTTP requests.
pub fn shared_streams() -> &'static BoardStreams {
    static STREAMS: std::sync::OnceLock<BoardStreams> = std::sync::OnceLock::new();
    STREAMS.get_or_init(|| BoardStreams::new(512, 64, 256).expect("board streams"))
}
/// Match one nonempty board segment, rejecting separators and control characters.
/// ```
/// use codetether_api::postgres::board_events_http::parse_events_route;
/// assert_eq!(parse_events_route("/v1/boards/ENG/events"), Some("ENG".into()));
/// ```
pub fn parse_events_route(path: &str) -> Option<String> {
    let id = path.strip_prefix("/v1/boards/")?.strip_suffix("/events")?;
    (!id.is_empty() && !id.chars().any(|c| c == '/' || c.is_control())).then(|| id.into())
}
/// Recognize the endpoint independently of the feature flag.
/// ```
/// assert!(codetether_api::postgres::board_events_http::recognizes("/v1/boards/ENG/events"));
/// ```
pub fn recognizes(path: &str) -> bool { parse_events_route(path).is_some() }

/// Authorize, replay committed tenant events, and subscribe with the original cursor.
/// ```no_run
/// # use codetether_api::{http::{Request, board_streams::BoardStreams}, policy::access::IdentityVerifier,
/// # postgres::{board_events_http::handle, loop_http::Services}};
/// fn serve(r: &Request, i: &impl IdentityVerifier, s: Services<'_>, b: &BoardStreams) {
///     let _ = handle(r, i, s, b);
/// }
/// ```
pub fn handle(request: &Request, identity: &impl IdentityVerifier, services: Services<'_>, streams: &BoardStreams) -> Outgoing {
    if !enabled() { return failure(404, "boards_disabled").into(); }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response.into();
    }
    let result = (|| -> Result<Outgoing, Error> {
        let Some(id) = parse_events_route(request.path()) else { return Ok(failure(404, "board_not_found").into()); };
        let actor = authorize(identity, &services, "boards:read", "board", &id)?;
        let mut headers = request.header_values("last-event-id");
        let raw = headers.next().and_then(|v| std::str::from_utf8(v).ok());
        if headers.next().is_some() { return Err(Error::Invalid); }
        let cursor = parse_cursor(raw);
        let mut c = open_tenant_tx(&services, &actor.tenant_id)?;
        let Some(board) = get_board(&mut c, &actor.tenant_id, &id)? else { return Ok(failure(404, "board_not_found").into()); };
        let Some(Value::String(board_uuid)) = board.get("id") else { return Err(Error::Unavailable); };
        if let Some(mut after) = cursor {
            loop {
                let events = replay::fetch_events_after(&mut c, &actor.tenant_id, board_uuid, after, 200)?;
                let count = events.len();
                for (seq, name, payload) in events {
                    match streams.publish(&actor.tenant_id, board_uuid, seq, &name, &payload) {
                        Ok(_) | Err(crate::http::board_streams::Error::Limit) => (),
                        Err(_) => return Err(Error::Unavailable),
                    }
                    after = seq;
                }
                if count < 200 { break; }
            }
        }
        if authorize(identity, &services, "boards:read", "board", &id)? != actor { return Err(Error::Forbidden); }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        let stream = streams.subscribe(&actor.tenant_id, board_uuid, cursor).map_err(|_| Error::Unavailable)?;
        Ok(Outgoing::Events(stream))
    })();
    result.unwrap_or_else(|error| match error {
        Error::Invalid => failure(422, "invalid_board_events_request").into(),
        Error::Forbidden => failure(403, "forbidden").into(),
        _ => failure(503, "board_events_unavailable").into(),
    })
}