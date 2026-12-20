//! Pure request construction followed by authorized HTTP dispatch.
//! Example: `assert!(codetether_api::postgres::mcp_boards::handles("board_list"));`
use super::*;
use crate::{http::{Header, Request, Response}, postgres::{mcp_ralph::encode_id, mcp_registry::output}};
/// Route with the original identity; example: `super::invoke("board_list", &Object::new(), identity, services)`.
pub(super) fn invoke(name: &str, args: &Object, identity: &impl IdentityVerifier, services: Services<'_>) -> Result<Object, HandlerError> {
    let r = request(name, args)?;
    let result = match name {
        "board_list" | "board_get" => boards::http::handle(&r, identity, services),
        "ticket_claim" | "ticket_heartbeat" | "ticket_handoff" | "ticket_release" => ticket_claim::http::handle(&r, identity, services),
        "ticket_link_forgejo" => ticket_forgejo::http::handle(&r, identity, services),
        _ => tickets::http::handle(&r, identity, services),
    };
    response(result, name)
}
/// Build without I/O; module-local example: `request("board_list", &Object::new()).unwrap()`.
pub(super) fn request(name: &str, args: &Object) -> Result<Request, HandlerError> {
    if ["tenant_id", "created_by_id", "created_by_type", "actor_type", "user_id"].iter().any(|k| args.contains_key(*k)) { return Err(HandlerError::InvalidParams); }
    super::validate(name, args)?;
    let id = |key| match args.get(key) {
        Some(Value::String(s)) => encode_id(s), _ => Err(HandlerError::InvalidParams),
    };
    let (method, mut target) = match name {
        "board_list" => ("GET", "/v1/boards".into()),
        "board_get" => ("GET", format!("/v1/boards/{}", id("board")?)),
        "ticket_list" => ("GET", format!("/v1/boards/{}/tickets", id("board")?)),
        "ticket_get" => ("GET", format!("/v1/tickets/{}", id("ticket")?)),
        "ticket_create" => ("POST", format!("/v1/boards/{}/tickets", id("board")?)),
        "ticket_update" => ("PATCH", format!("/v1/tickets/{}", id("ticket")?)),
        "ticket_claim" => match (args.contains_key("ticket"), args.contains_key("board")) {
            (true, false) => ("POST", format!("/v1/tickets/{}/claim", id("ticket")?)),
            (false, true) => ("POST", format!("/v1/boards/{}/tickets/claim-next", id("board")?)),
            _ => return Err(HandlerError::InvalidParams),
        },
        _ => {
            let suffix = match name { "ticket_transition" => "transition", "ticket_comment" => "comments", "ticket_link_forgejo" => "forgejo-links", "ticket_heartbeat" => "heartbeat", "ticket_handoff" => "handoff", "ticket_release" => "release", _ => return Err(HandlerError::Unsupported) };
            ("POST", format!("/v1/tickets/{}/{suffix}", id("ticket")?))
        }
    };
    if name == "board_list" && args.get("include_archived") == Some(&Value::Bool(true)) { target.push_str("?include_archived=true"); }
    if name == "ticket_list" {
        let mut query = Vec::new();
        for key in ["category", "label", "target_agent_name", "priority", "claimable_only", "limit"] {
            if let Some(v) = args.get(key) {
                let text = match v { Value::String(s) => s.clone(), _ => json::encode(v) };
                let encoded: String = text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect();
                query.push(format!("{key}={encoded}"));
            }
        }
        if !query.is_empty() { target.push('?'); target.push_str(&query.join("&")); }
    }
    let mut r = Request { method: method.into(), target, headers: vec![], trailers: vec![], body: vec![] };
    if method != "GET" {
        let mut body = args.clone(); body.remove("board"); body.remove("ticket");
        r.headers.push(Header { name: "Content-Type".into(), value: b"application/json".to_vec() });
        r.body = json::encode(&Value::Object(body)).into_bytes();
    }
    Ok(r)
}
/// Map real HTTP responses; module-local example: `response(Response::json(200, &Value::Object(Object::new())), "ticket_get").unwrap()`.
pub(super) fn response(r: Response, name: &str) -> Result<Object, HandlerError> {
    match r.status {
        200 | 201 | 404 | 409 => (),
        204 => return output(false, Object::from([("claimed".into(), Value::Bool(false))])),
        401 => return Err(HandlerError::Unauthorized), 403 => return Err(HandlerError::Forbidden),
        400 | 422 => return Err(HandlerError::InvalidParams), _ => return Err(HandlerError::Unavailable),
    }
    let parsed = std::str::from_utf8(&r.body).ok().and_then(|s| json::parse(s).ok());
    let value = match parsed {
        Some(v) => v,
        None if matches!(r.status, 404 | 409) => Value::Object(Object::from([("error".into(), Value::String(format!("HTTP {}", r.status)))])),
        None => return Err(HandlerError::Unavailable),
    };
    let body = match value { Value::Object(o) => o, v => Object::from([(
        (if name == "board_list" { "boards" } else if name == "ticket_list" { "tickets" } else { "result" }).into(), v)]) };
    output(matches!(r.status, 404 | 409), body)
}