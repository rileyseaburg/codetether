//! Feature-gated REST links; example: `use codetether_api::postgres::ticket_forgejo::http::handle;`
//! Examples assume the separately owned PostgreSQL module-registration step.
use super::{repo, routes};
use crate::{http::{Request, Response}, json::{Object, Value}, policy::access::IdentityVerifier,
    postgres::{Transaction, boards::{enabled, auth::{authorize, open_tenant_tx, parse_json_object}},
        execution_claim::{Error, command}, execution_rest::{failure, no_store}, loop_http::Services}};
/// Recognize exactly the Forgejo link subresource, independently of the feature flag.
/// ```rust
/// use codetether_api::postgres::ticket_forgejo::http::recognizes;
/// assert!(recognizes("/v1/tickets/ENG-1/forgejo-links"));
/// ```
pub fn recognizes(path: &str) -> bool { routes::parse_links_route(path).is_some() }

/// Dispatch with tenant isolation and renewed authorization immediately before commit.
/// ```no_run
/// # use codetether_api::{http::Request, policy::access::IdentityVerifier, postgres::{loop_http::Services, ticket_forgejo::http::handle}};
/// fn serve(r: &Request, i: &impl IdentityVerifier, s: Services<'_>) { let _ = handle(r, i, s); }
/// ```
pub fn handle(request: &Request, identity: &impl IdentityVerifier, services: Services<'_>) -> Response {
    if !enabled() { return failure(404, "boards_disabled"); }
    let Some(id) = routes::parse_links_route(request.path()) else { return failure(404, "ticket_not_found") };
    let method = request.method.as_str();
    let permission = match method {
        "GET" => "tickets:read", "POST" => "tickets:write",
        _ => { let mut r = failure(405, "method_not_allowed"); r.headers.push(("Allow".into(), "GET, POST".into())); return r; }
    };
    let actor = match authorize(identity, &services, permission, "ticket", &id) { Ok(a) => a, Err(e) => return error(e) };
    if request.target.contains('?') || (method == "GET" && !request.body.is_empty()) { return error(Error::Invalid); }
    let body = if method == "POST" {
        match parse_json_object(request, 1024 * 1024) { Ok(body) => body, Err(e) => return error(e) }
    } else { Object::new() };
    let mut c = match open_tenant_tx(&services, &actor.tenant_id) { Ok(c) => c, Err(e) => return error(e) };
    let result = (|| -> Result<Option<(u16, Value)>, Error> {
        let (status, value) = if method == "GET" {
            (200, repo::list_links(&mut c, &actor.tenant_id, &id)?)
        } else {
            (201, repo::upsert_link(&mut c, &actor, &id, &body)?.map(Value::Object))
        };
        let Some(value) = value else { return Ok(None) };
        if authorize(identity, &services, permission, "ticket", &id)? != actor { return Err(Error::Forbidden); }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(Some((status, value)))
    })();
    match result {
        Ok(Some((status, value))) => no_store(Response::json(status, &value)),
        other => {
            let _ = command(&mut c, "ROLLBACK", Transaction::Idle);
            match other { Ok(None) => failure(404, "ticket_not_found"), Err(e) => error(e), _ => unreachable!() }
        }
    }
}
fn error(e: Error) -> Response {
    match e {
        Error::Invalid => failure(422, "invalid_forgejo_link_request"),
        Error::Forbidden => failure(403, "forbidden"),
        Error::Conflict => failure(409, "forgejo_link_conflict"),
        Error::Unavailable => failure(503, "forgejo_link_unavailable"),
        Error::OutcomeUnknown => failure(503, "forgejo_link_outcome_unknown"),
    }
}