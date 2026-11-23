//! Tenant-scoped anomaly detection with atomic, deduplicated critical alerts.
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
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/finops/anomalies";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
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
    let days = match days(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_anomaly_window"),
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
        one(
            &mut conn,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
            &[Some(&tenant)],
        )?
        .ok_or(Error::Unavailable)?;
        let result = one(
            &mut conn,
            include_str!("../../sql/finops_anomalies.sql"),
            &[
                Some(&tenant),
                Some(&days.to_string()),
                Some(&now.isoformat()),
            ],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(result)
    })();
    match result {
        Ok(mut v) => match v.remove("rows") {
            Some(rows @ Value::Array(_)) => no_store(Response::json(200, &rows)),
            _ => failure(503, "anomaly_detection_unavailable"),
        },
        Err(_) => failure(503, "anomaly_detection_unavailable"),
    }
}
fn days(request: &Request) -> Result<u32, ()> {
    if !request.body.is_empty() {
        return Err(());
    }
    let mut result = 14;
    let mut seen = false;
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (k, v) = pair.split_once('=').ok_or(())?;
        let decode = crate::conversations::session_listing_http::decode;
        if seen || decode(k).as_deref() != Some("lookback_days") {
            return Err(());
        }
        seen = true;
        result = decode(v).ok_or(())?.parse().map_err(|_| ())?;
        if !(3..=90).contains(&result) {
            return Err(());
        }
    }
    Ok(result)
}
