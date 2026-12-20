//! Ticket HTTP dispatch; registration is deliberately left to the wiring step.
//! Example: `assert!(codetether_api::postgres::tickets::http::recognizes("/v1/tickets/ENG-1"));`
use super::*;
use super::routes::{TicketRoute as R, parse_route};
use crate::{http::{Request,Response},policy::access::IdentityVerifier};
use crate::postgres::{Transaction,loop_http::Services,execution_claim::command,execution_rest::{failure,no_store},boards::{enabled as boards_enabled,auth::{authorize,open_tenant_tx,parse_json_object}}};
/// Whether this handler owns the exact path, excluding Wave 2 endpoints.
/// ```rust
/// use codetether_api::postgres::tickets::http::recognizes;
/// assert!(!recognizes("/v1/tickets/ENG-1/claim"));
/// ```
pub fn recognizes(path: &str) -> bool { parse_route(path).is_some() }
/// Dispatch with tenant authorization repeated immediately before commit.
/// ```no_run
/// # use codetether_api::{http::Request,policy::access::IdentityVerifier,postgres::{loop_http::Services,tickets::http::handle}};
/// # fn example(r: &Request, i: &impl IdentityVerifier, s: Services<'_>) {
/// let response = handle(r,i,s);
/// # }
/// ```
pub fn handle(request: &Request, identity: &impl IdentityVerifier, services: Services<'_>) -> Response {
    if !boards_enabled() { return failure(404,"boards_disabled"); }
    let Some(route) = parse_route(request.path()) else { return failure(404,"ticket_not_found") };
    let method = request.method.as_str();
    let (id,kind,allow) = match &route {
        R::BoardTickets(id) => (id,"board","GET, POST"), R::Detail(id) => (id,"ticket","GET, PATCH"),
        R::DependencyItem(id,_) => (id,"ticket","DELETE"), R::Transition(id) | R::Dependencies(id) | R::Comments(id) => (id,"ticket","POST"),
    };
    if !allow.split(", ").any(|m| m==method) { let mut r = failure(405,"method_not_allowed"); r.headers.push(("Allow".into(),allow.into())); return r; }
    let permission = if method=="GET" { "tickets:read" } else { "tickets:write" };
    let actor = match authorize(identity,&services,permission,kind,id) { Ok(a) => a, Err(e) => return error(e) };
    let query = request.target.split_once('?').map(|(_,q)| q);
    if (query.is_some() && !(method=="GET" && matches!(route,R::BoardTickets(_)))) || ((method=="GET" || method=="DELETE") && !request.body.is_empty()) { return failure(422,"invalid_ticket_request"); }
    let body = if matches!(method,"POST" | "PATCH") {
        match parse_json_object(request,1024*1024) { Ok(b) => b, Err(e) => return error(e) }
    } else { Object::new() };
    let mut c = match open_tenant_tx(&services,&actor.tenant_id) { Ok(c) => c, Err(e) => return error(e) };
    let result = (|| {
        let (status,value) = match (&route,method) {
            (R::BoardTickets(board),"GET") => (200,super::query_repo::list_tickets(&mut c,&actor.tenant_id,board,query)?),
            (R::BoardTickets(board),"POST") => {
                if super::board(&mut c,&actor.tenant_id,board,false)?.is_none() { return Ok(None); }
                let (row,new) = super::create_repo::create_ticket(&mut c,&actor,board,&body)?; (if new {201} else {200},Some(Value::Object(row)))
            },
            (R::Detail(id),"GET") => (200,super::query_repo::get_ticket(&mut c,&actor.tenant_id,id)?.map(Value::Object)),
            (R::Detail(id),"PATCH") => (200,super::mutate_repo::patch_ticket(&mut c,&actor,id,&body)?.map(Value::Object)),
            (R::Transition(id),"POST") => (200,super::mutate_repo::transition_ticket(&mut c,&actor,id,&body)?.map(Value::Object)),
            (R::Comments(id),"POST") => (201,super::comments_repo::add_comment(&mut c,&actor,id,&body)?.map(Value::Object)),
            (R::Dependencies(id),"POST") => {
                if super::ticket(&mut c,&actor.tenant_id,id,false)?.is_none() { return Ok(None); }
                (200,Some(Value::Object(super::deps_repo::add_dependency(&mut c,&actor,id,&body)?)))
            },
            (R::DependencyItem(id,dep),"DELETE") => {
                let removed = super::deps_repo::remove_dependency(&mut c,&actor,id,dep)?;
                (200,removed.then(|| Value::Object(Object::from([("removed".into(),Value::Bool(true))]))))
            },
            _ => return Err(Error::Invalid),
        };
        let Some(value) = value else { return Ok(None) };
        let again = authorize(identity,&services,permission,kind,id)?;
        if again.tenant_id!=actor.tenant_id || again.user_id!=actor.user_id || again.actor_type!=actor.actor_type { return Err(Error::Forbidden); }
        command(&mut c,"COMMIT",Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        if matches!(method,"POST" | "PATCH" | "DELETE") {
            let board_id = match &value { Value::Object(obj) => obj.get("board_id").and_then(|v| match v { Value::String(id) => Some(id.as_str()), _ => None }), _ => None }
                .or_else(|| match &route { R::BoardTickets(board) => Some(board.as_str()), _ => None });
            if let Some(board_id) = board_id { crate::postgres::board_events_http::publish::broadcast_recent(services.database, &actor.tenant_id, board_id); }
        }
        Ok(Some((status,value)))
    })();
    match result {
        Ok(Some((status,value))) => no_store(Response::json(status,&value)),
        other => { let _ = command(&mut c,"ROLLBACK",Transaction::Idle); match other { Ok(None) => failure(404,"ticket_not_found"), Err(e) => error(e), _ => unreachable!() } },
    }
}
fn error(e: Error) -> Response {
    match e {
        Error::Invalid => failure(422,"invalid_ticket_request"), Error::Forbidden => failure(403,"forbidden"),
        Error::Conflict => failure(409,"ticket_conflict"), Error::OutcomeUnknown => failure(503,"ticket_outcome_unknown"),
        Error::Unavailable => failure(503,"ticket_unavailable"),
    }
}