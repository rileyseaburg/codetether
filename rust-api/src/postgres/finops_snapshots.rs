//! Explicit, tenant-scoped daily snapshot construction.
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
pub const PATH: &str = "/v1/finops/snapshots/build";
fn date(request: &Request) -> Result<Option<String>, ()> {
    if !request.body.is_empty() {
        return Err(());
    }
    let mut date = None;
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (k, v) = pair.split_once('=').ok_or(())?;
        let decode = crate::conversations::session_listing_http::decode;
        if date.is_some() || decode(k).as_deref() != Some("snapshot_date") {
            return Err(());
        }
        let v = decode(v).ok_or(())?;
        if v.len() != 10
            || !v.bytes().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
        {
            return Err(());
        }
        Timestamp::from_value(&Value::String(format!("{v}T00:00:00Z"))).map_err(|_| ())?;
        date = Some(v);
    }
    Ok(date)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "billing:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let date = match date(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_snapshot_date"),
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        for sql in [
            "SET LOCAL statement_timeout='15s'",
            "SET LOCAL TIME ZONE 'UTC'",
        ] {
            let result = conn.query(sql, &[]).map_err(|_| Error::Unavailable)?;
            if result.command != "SET" || result.transaction != Transaction::InTransaction {
                return Err(Error::Unavailable);
            }
        }
        let result=one(&mut conn,"SELECT jsonb_build_object('status','ok','snapshots_created',build_daily_snapshot($1,COALESCE($2::date,($3::timestamptz AT TIME ZONE 'UTC')::date-1)))",&[Some(&tenant),date.as_deref(),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(result)
    })();
    match result {
        Ok(v) => no_store(Response::json(200, &Value::Object(v))),
        Err(_) => failure(503, "snapshot_build_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_dates_and_duplicate_parameters() {
        let req = |s: &str| Request {
            method: "POST".into(),
            target: format!("{PATH}{s}"),
            body: vec![],
            headers: vec![],
            trailers: vec![],
        };
        assert_eq!(date(&req("")).unwrap(), None);
        assert_eq!(
            date(&req("?snapshot_date=2024-02-29")).unwrap(),
            Some("2024-02-29".into())
        );
        for q in [
            "?snapshot_date=2025-02-29",
            "?snapshot_date=2025-13-01",
            "?snapshot_date=2025-01-01&snapshot_date=2025-01-02",
            "?snapshot_date=",
            "?tenant_id=t2",
        ] {
            assert!(date(&req(q)).is_err());
        }
    }
}
