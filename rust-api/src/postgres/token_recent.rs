//! Recent usage for the verified tenant; exact decimal currency conversion.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
};
pub const PATH: &str = "/v1/token-billing/usage/recent";
fn limit(request: &Request) -> Result<u16, ()> {
    if !request.body.is_empty() {
        return Err(());
    }
    let mut limit = None;
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (k, v) = pair.split_once('=').ok_or(())?;
        let decode = crate::conversations::session_listing_http::decode;
        if decode(k).as_deref() != Some("limit") || limit.is_some() {
            return Err(());
        }
        let value = decode(v).ok_or(())?.parse::<u16>().map_err(|_| ())?;
        if !(1..=500).contains(&value) {
            return Err(());
        }
        limit = Some(value);
    }
    Ok(limit.unwrap_or(50))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "billing:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let limit = match limit(request) {
        Ok(v) => v.to_string(),
        Err(()) => return failure(422, "invalid_usage_request"),
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let result = conn
            .query("SET LOCAL statement_timeout='15s'", &[])
            .map_err(|_| Error::Unavailable)?;
        if result.command != "SET" || result.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        let mut row = one(
            &mut conn,
            include_str!("../../sql/token_recent.sql"),
            &[Some(&tenant), Some(&limit)],
        )?
        .ok_or(Error::Unavailable)?;
        let value = row.remove("rows").ok_or(Error::Unavailable)?;
        if !matches!(value, Value::Array(_)) {
            return Err(Error::Unavailable);
        }
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "usage_unavailable"),
    }
}
