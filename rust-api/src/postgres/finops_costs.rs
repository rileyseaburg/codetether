//! Tenant-scoped cost reporting with precise database decimal aggregation.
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
use std::collections::BTreeSet;
pub fn matches(path: &str) -> bool {
    matches!(path, "/v1/finops/cost-breakdown" | "/v1/finops/cost-trend")
}
fn filter(request: &Request) -> Result<(String, u32), ()> {
    if !request.body.is_empty() {
        return Err(());
    }
    let mut group = "model".to_owned();
    let mut days = 30;
    let mut seen = BTreeSet::new();
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (key, value) = pair.split_once('=').ok_or(())?;
        let decode = crate::conversations::session_listing_http::decode;
        let key = decode(key).ok_or(())?;
        let value = decode(value).ok_or(())?;
        if !seen.insert(key.clone()) {
            return Err(());
        }
        match key.as_str() {
            "days" => {
                days = value.parse().map_err(|_| ())?;
                if !(1..=365).contains(&days) {
                    return Err(());
                }
            }
            "group_by"
                if request.path().ends_with("cost-breakdown")
                    && ["model", "user", "project", "environment", "day"]
                        .contains(&value.as_str()) =>
            {
                group = value
            }
            _ => return Err(()),
        }
    }
    Ok((group, days))
}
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
    let (group, days) = match filter(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_cost_filter"),
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        for (sql, tag) in [
            ("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY", "BEGIN"),
            ("SET LOCAL statement_timeout='15s'", "SET"),
        ] {
            let result = conn.query(sql, &[]).map_err(|_| Error::Unavailable)?;
            if result.command != tag || result.transaction != Transaction::InTransaction {
                return Err(Error::Unavailable);
            }
        }
        let days = days.to_string();
        let now = now.isoformat();
        let mut args = vec![
            Some(tenant.as_str()),
            Some(days.as_str()),
            Some(now.as_str()),
        ];
        let sql = if request.path().ends_with("cost-breakdown") {
            args.push(Some(&group));
            include_str!("../../sql/finops_cost_breakdown.sql")
        } else {
            include_str!("../../sql/finops_cost_trend.sql")
        };
        let mut row = one(&mut conn, sql, &args)?.ok_or(Error::Unavailable)?;
        let rows = row.remove("rows").ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(rows)
    })();
    match result {
        Ok(rows @ Value::Array(_)) => no_store(Response::json(200, &rows)),
        _ => failure(503, "cost_report_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unbounded_or_unknown_filters() {
        let req = |query: &str| Request {
            method: "GET".into(),
            target: format!("/v1/finops/cost-breakdown{query}"),
            body: vec![],
            headers: vec![],
            trailers: vec![],
        };
        assert_eq!(
            filter(&req("?group_by=project&days=7")).unwrap(),
            ("project".into(), 7)
        );
        for query in [
            "?days=0",
            "?days=366",
            "?days=1&days=2",
            "?group_by=sql",
            "?tenant_id=other",
        ] {
            assert!(filter(&req(query)).is_err());
        }
    }
}
