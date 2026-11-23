//! Cost-alert reads and acknowledgement bound to verified tenant/user claims.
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
use std::collections::BTreeSet;
pub enum Route {
    List,
    Summary,
    Acknowledge(String),
}
pub fn route(path: &str) -> Option<Route> {
    match path {
        "/v1/finops/alerts" => Some(Route::List),
        "/v1/finops/alerts/summary" => Some(Route::Summary),
        _ => {
            let id = path
                .strip_prefix("/v1/finops/alerts/")?
                .strip_suffix("/acknowledge")?;
            (!id.is_empty() && !id.contains('/')).then(|| Route::Acknowledge(id.into()))
        }
    }
}
fn filter(request: &Request, list: bool) -> Result<(bool, u32), ()> {
    if !request.body.is_empty() {
        return Err(());
    }
    let mut only = false;
    let mut limit = 50;
    let mut seen = BTreeSet::new();
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        if !list {
            return Err(());
        }
        let (k, v) = pair.split_once('=').ok_or(())?;
        let decode = crate::conversations::session_listing_http::decode;
        let k = decode(k).ok_or(())?;
        let v = decode(v).ok_or(())?;
        if !seen.insert(k.clone()) {
            return Err(());
        }
        match k.as_str() {
            "limit" => {
                limit = v.parse().map_err(|_| ())?;
                if !(1..=500).contains(&limit) {
                    return Err(());
                }
            }
            "unacknowledged_only" => {
                only = match v.to_ascii_lowercase().as_str() {
                    "true" | "1" | "on" | "yes" => true,
                    "false" | "0" | "off" | "no" => false,
                    _ => return Err(()),
                }
            }
            _ => return Err(()),
        }
    }
    Ok((only, limit))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Option<Response> {
    let route = route(request.path())?;
    let write = matches!(route, Route::Acknowledge(_));
    let (tenant, user) = match authorize(
        identity,
        &services,
        if write {
            "billing:write"
        } else {
            "billing:read"
        },
    ) {
        Ok(v) => v,
        Err(r) => return Some(r),
    };
    let method = if write { "POST" } else { "GET" };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return Some(r);
    }
    let (only, limit) = match filter(request, matches!(route, Route::List)) {
        Ok(v) => v,
        Err(()) => return Some(failure(422, "invalid_alert_filter")),
    };
    if let Route::Acknowledge(id) = &route
        && !id.parse::<i64>().is_ok_and(|n| n > 0)
    {
        return Some(failure(422, "invalid_alert_id"));
    }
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
        let value=match route {
            Route::List=>{let mut row=one(&mut conn,"SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(to_jsonb(q) ORDER BY created_at DESC,id DESC),'[]'::jsonb)) FROM (SELECT id,alert_type,severity,title,message,threshold_value,actual_value,metadata,acknowledged,notified,created_at FROM cost_alerts WHERE tenant_id=$1 AND (NOT $2::boolean OR acknowledged=FALSE) ORDER BY created_at DESC,id DESC LIMIT $3::int) q",&[Some(&tenant),Some(if only {"true"} else {"false"}),Some(&limit.to_string())])?.ok_or(Error::Unavailable)?;Some(row.remove("rows").ok_or(Error::Unavailable)?)},
            Route::Summary=>one(&mut conn,"SELECT jsonb_build_object('total',COUNT(*),'critical',COUNT(*) FILTER (WHERE severity='critical'),'warning',COUNT(*) FILTER (WHERE severity='warning'),'info',COUNT(*) FILTER (WHERE severity='info')) FROM cost_alerts WHERE tenant_id=$1 AND acknowledged=FALSE",&[Some(&tenant)])?.map(Value::Object),
            Route::Acknowledge(id)=>one(&mut conn,"WITH updated AS (UPDATE cost_alerts SET acknowledged=TRUE,acknowledged_by=$3,acknowledged_at=NOW() WHERE tenant_id=$1 AND id=$2::bigint RETURNING id) SELECT jsonb_build_object('status','acknowledged') FROM updated",&[Some(&tenant),Some(&id),Some(&user)])?.map(Value::Object)
        };
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    Some(match result {
        Ok(Some(value)) => no_store(Response::json(200, &value)),
        Ok(None) => failure(404, "alert_not_found"),
        Err(_) => failure(503, "alerts_unavailable"),
    })
}
