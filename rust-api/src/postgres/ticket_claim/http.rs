//! Claim-only HTTP dispatch, deliberately not registered by this module.
//! Example: `use codetether_api::postgres::ticket_claim::http::handle;`
use super::{*, routes::{ClaimRoute as R, parse_route}};
use crate::{http::{Request, Response}, policy::access::IdentityVerifier,
    postgres::{Transaction, execution_claim::command, execution_rest::{failure, no_store},
    loop_http::Services, boards::{enabled, auth::{authorize, open_tenant_tx, parse_json_object}}}};
/// Whether the exact path belongs to the claim handler.
/// ```rust
/// use codetether_api::postgres::ticket_claim::http::recognizes;
/// assert!(recognizes("/v1/tickets/ENG-1/claim"));
/// assert!(!recognizes("/v1/tickets/ENG-1"));
/// ```
pub fn recognizes(path: &str) -> bool { parse_route(path).is_some() }
/// Dispatch a POST in a tenant transaction and reauthorize before commit.
/// ```no_run
/// # use codetether_api::{http::Request,policy::access::IdentityVerifier,postgres::{loop_http::Services,ticket_claim::http::handle}};
/// # fn example(r: &Request, i: &impl IdentityVerifier, s: Services<'_>) {
/// let response = handle(r,i,s);
/// # }
/// ```
pub fn handle(request: &Request, identity: &impl IdentityVerifier, services: Services<'_>) -> Response {
    if !enabled() { return failure(404,"boards_disabled"); }
    let Some(route) = parse_route(request.path()) else { return failure(404,"ticket_not_found") };
    if request.method.as_str()!="POST" { let mut r = failure(405,"method_not_allowed"); r.headers.push(("Allow".into(),"POST".into())); return r; }
    let (kind,id) = match &route { R::ClaimNext(id) => ("board",id), R::Claim(id)|R::Heartbeat(id)|R::Release(id)|R::Handoff(id) => ("ticket",id) };
    let actor = match authorize(identity,&services,"tickets:claim",kind,id) { Ok(a) => a, Err(e) => return error(e) };
    if request.target.contains('?') { return error(Error::Invalid); }
    let body = match parse_json_object(request,1024*1024) { Ok(b) => b, Err(e) => return error(e) };
    let mut c = match open_tenant_tx(&services,&actor.tenant_id) { Ok(c) => c, Err(e) => return error(e) };
    let result = (|| {
        let row = match &route {
            R::ClaimNext(id) => claim_repo::claim_next_ticket(&mut c,&actor,id,&body),
            R::Claim(id) => claim_repo::claim_ticket(&mut c,&actor,id,&body),
            R::Heartbeat(id) => lease_repo::heartbeat_ticket(&mut c,&actor,id,&body),
            R::Release(id) => lease_repo::release_ticket(&mut c,&actor,id,&body),
            R::Handoff(id) => lease_repo::handoff_ticket(&mut c,&actor,id,&body),
        }?;
        if row.is_none() && !matches!(route,R::ClaimNext(_)) { return Ok(None); }
        let again = authorize(identity,&services,"tickets:claim",kind,id)?;
        if again.tenant_id!=actor.tenant_id || again.user_id!=actor.user_id || again.actor_type!=actor.actor_type { return Err(Error::Forbidden); }
        command(&mut c,"COMMIT",Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        if let Some(board_id) = row.as_ref().and_then(|obj| obj.get("board_id"))
            .and_then(|value| match value { Value::String(id) => Some(id.as_str()), _ => None }) {
            crate::postgres::board_events_http::publish::broadcast_recent(services.database, &actor.tenant_id, board_id);
        }
        let response = match row {
            Some(row) => no_store(Response::json(200,&Value::Object(row))),
            None => no_store(Response { status:204, headers:Vec::new(), body:Vec::new() }),
        };
        Ok(Some(response))
    })();
    match result {
        Ok(Some(response)) => response,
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