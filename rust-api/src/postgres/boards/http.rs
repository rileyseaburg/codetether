//! Board REST dispatch; ticket/event paths remain owned by their respective handlers.
//! ```rust
//! assert!(codetether_api::postgres::boards::http::recognizes("/v1/boards/ENG"));
//! ```
use super::{auth, repo, columns_repo, routes::{self, BoardRoute}};
use crate::{http::{Request, Response}, json::{Object, Value}, policy::access::IdentityVerifier,
    postgres::{Transaction, execution_claim::{Error, command}, execution_rest::{failure, no_store}, loop_http::Services}};
/// Recognize board-only paths, independently of the feature flag.
/// ```rust
/// assert!(!codetether_api::postgres::boards::http::recognizes("/v1/boards/ENG/tickets"));
/// ```
pub fn recognizes(path: &str) -> bool { routes::parse_route(path).is_some() }
/// Dispatch an authenticated request, committing only after renewed authorization.
/// ```no_run
/// # use codetether_api::{http::Request, policy::access::IdentityVerifier, postgres::{boards::http::handle, loop_http::Services}};
/// fn serve(r: &Request, i: &impl IdentityVerifier, s: Services<'_>) { let _ = handle(r, i, s); }
/// ```
pub fn handle(request: &Request, identity: &impl IdentityVerifier, services: Services<'_>) -> Response {
    if !super::enabled() { return failure(404, "boards_disabled"); }
    let result = (|| -> Result<Response, Error> {
        let Some(route) = routes::parse_route(request.path()) else { return Ok(failure(404, "board_not_found")); };
        let method = request.method.as_str();
        let permission = match method {
            "GET" => "boards:read", "DELETE" => "boards:delete",
            "POST" | "PATCH" | "PUT" => "boards:write", _ => return Ok(failure(405, "method_not_allowed")),
        };
        if !matches!((&route, method), (BoardRoute::Collection, "GET" | "POST")
            | (BoardRoute::Detail(_), "GET" | "PATCH" | "PUT" | "DELETE")
            | (BoardRoute::Columns(_), "GET" | "PUT")) { return Ok(failure(405, "method_not_allowed")); }
        let resource_id = match &route { BoardRoute::Collection => "", BoardRoute::Detail(id) | BoardRoute::Columns(id) => id };
        let actor = auth::authorize(identity, &services, permission, "board", resource_id)?;
        let body = if matches!(method, "POST" | "PATCH" | "PUT") { auth::parse_json_object(request, 65536)? }
            else { if !request.body.is_empty() { return Err(Error::Invalid); } Object::new() };
        let include_archived = match request.target.split_once('?').map(|(_, q)| q) {
            None => false,
            Some(q) if matches!(route, BoardRoute::Collection) && method == "GET" => match q {
                "include_archived=true" => true, "include_archived=false" | "" => false, _ => return Err(Error::Invalid),
            },
            _ => return Err(Error::Invalid),
        };
        let mut c = auth::open_tenant_tx(&services, &actor.tenant_id)?;
        let tenant = actor.tenant_id.as_str();
        let (status, value) = match (&route, method) {
            (BoardRoute::Collection, "GET") => (200, repo::list_boards(&mut c, tenant, include_archived)?),
            (BoardRoute::Collection, "POST") => {
                let mut body = body;
                let normalized_key = match body.get("key") {
                    Some(Value::String(key)) => crate::boards::keys::normalize_board_key(key),
                    _ => return Ok(failure(422, "invalid_board_key: must be 2-16 uppercase letters or digits starting with a letter (e.g. ENG)")),
                };
                if !crate::boards::keys::validate_board_key(&normalized_key) {
                    return Ok(failure(422, "invalid_board_key: must be 2-16 uppercase letters or digits starting with a letter (e.g. ENG)"));
                }
                body.insert("key".into(), Value::String(normalized_key));
                match body.get("name") {
                    Some(Value::String(name)) if !name.trim().is_empty() && name.chars().count() <= 128 && !name.contains('\0') => {}
                    _ => return Ok(failure(422, "invalid_board_name: must be 1-128 non-blank characters")),
                }
                (201, Value::Object(repo::create_board(&mut c, &actor, &body)?))
            }
            (BoardRoute::Detail(id), "GET") => match repo::get_board(&mut c, tenant, id)? {
                Some(row) => (200, Value::Object(row)), None => return Ok(failure(404, "board_not_found")),
            },
            (BoardRoute::Detail(id), "PATCH" | "PUT") => match repo::update_board(&mut c, tenant, id, &body)? {
                Some(row) => (200, Value::Object(row)), None => return Ok(failure(404, "board_not_found")),
            },
            (BoardRoute::Detail(id), "DELETE") => {
                if !repo::archive_board(&mut c, tenant, id)? { return Ok(failure(404, "board_not_found")); }
                (200, Value::Object(Object::from([("archived".into(), Value::Bool(true))])))
            },
            (BoardRoute::Columns(id), "GET" | "PUT") => {
                let Some(board) = repo::get_board(&mut c, tenant, id)? else { return Ok(failure(404, "board_not_found")); };
                let Some(Value::String(id)) = board.get("id") else { return Err(Error::Unavailable); };
                (200, if method == "GET" { columns_repo::list_columns(&mut c, tenant, id)? }
                    else { columns_repo::replace_columns(&mut c, tenant, id, &body)? })
            },
            _ => return Ok(failure(405, "method_not_allowed")),
        };
        if auth::authorize(identity, &services, permission, "board", resource_id)? != actor { return Err(Error::Forbidden); }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(no_store(Response::json(status, &value)))
    })();
    result.unwrap_or_else(|error| match error {
        Error::Invalid => failure(422, "invalid_board_request"), Error::Forbidden => failure(403, "forbidden"),
        Error::Conflict => failure(409, "board_conflict"), Error::Unavailable => failure(503, "board_unavailable"),
        Error::OutcomeUnknown => failure(503, "board_outcome_unknown"),
    })
}