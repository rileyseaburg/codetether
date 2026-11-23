//! Monthly ledger totals for the verified tenant.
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
pub const PATH: &str = "/v1/token-billing/usage/summary";
fn month(request: &Request, now: &crate::timestamp::Timestamp) -> Result<String, ()> {
    if !request.body.is_empty() {
        return Err(());
    }
    let mut month = None;
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (k, v) = pair.split_once('=').ok_or(())?;
        let decode = crate::conversations::session_listing_http::decode;
        if decode(k).as_deref() != Some("month") || month.is_some() {
            return Err(());
        }
        let value = decode(v).ok_or(())?;
        let bytes = value.as_bytes();
        if bytes.len() != 7
            || bytes[4] != b'-'
            || !bytes[..4]
                .iter()
                .chain(bytes[5..].iter())
                .all(u8::is_ascii_digit)
            || &value[..4] == "0000"
            || !(1..=12).contains(&value[5..].parse::<u8>().map_err(|_| ())?)
        {
            return Err(());
        }
        month = Some(value);
    }
    Ok(format!(
        "{}-01T00:00:00+00:00",
        month.unwrap_or_else(|| now.isoformat()[..7].to_owned())
    ))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &crate::timestamp::Timestamp,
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
    let month = match month(request, now) {
        Ok(v) => v,
        Err(()) => return failure(400, "invalid_month_request"),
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
        let row = one(
            &mut conn,
            include_str!("../../sql/token_summary.sql"),
            &[Some(&tenant), Some(&month)],
        )?
        .ok_or(Error::Unavailable)?;
        let value = Value::Object(row);
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(_) => failure(503, "usage_unavailable"),
    }
}
