//! Tenant-scoped recommendation reads and dismissal.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Value},
    policy::access::IdentityVerifier,
};
pub fn matches(path: &str) -> bool {
    path == "/v1/finops/recommendations"
        || path
            .strip_prefix("/v1/finops/recommendations/")
            .and_then(|s| s.strip_suffix("/dismiss"))
            .is_some_and(|s| !s.is_empty() && !s.contains('/'))
}
fn input(request: &Request) -> Result<(Option<i64>, String), ()> {
    if request.path() == "/v1/finops/recommendations" {
        if !request.body.is_empty() {
            return Err(());
        }
        let mut status = "open".to_owned();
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
            if decode(k).as_deref() != Some("status") || seen {
                return Err(());
            }
            seen = true;
            status = decode(v).ok_or(())?;
            if !["open", "accepted", "dismissed", "implemented"].contains(&status.as_str()) {
                return Err(());
            }
        }
        Ok((None, status))
    } else {
        if request.target.contains('?') || request.body.len() > 16384 {
            return Err(());
        }
        let id = request
            .path()
            .strip_prefix("/v1/finops/recommendations/")
            .and_then(|s| s.strip_suffix("/dismiss"))
            .ok_or(())?
            .parse::<i64>()
            .map_err(|_| ())?;
        if id <= 0 {
            return Err(());
        }
        let Value::Object(fields) =
            json::parse(std::str::from_utf8(&request.body).map_err(|_| ())?).map_err(|_| ())?
        else {
            return Err(());
        };
        if fields.keys().any(|k| k != "reason") {
            return Err(());
        }
        let reason = match fields.get("reason") {
            None => String::new(),
            Some(Value::String(s)) if s.len() <= 8192 && !s.contains('\0') => s.clone(),
            _ => return Err(()),
        };
        Ok((Some(id), reason))
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let write = request.path().ends_with("/dismiss");
    let (tenant, _) = match authorize(
        identity,
        &services,
        if write {
            "billing:write"
        } else {
            "billing:read"
        },
    ) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let method = if write { "POST" } else { "GET" };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return r;
    }
    let (id, value) = match input(request) {
        Ok(v) => v,
        Err(()) => return failure(422, "invalid_recommendation_request"),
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
        let response = if let Some(id) = id {
            one(&mut conn,"WITH updated AS (UPDATE cost_recommendations SET status='dismissed',dismissed_reason=$3,updated_at=NOW() WHERE tenant_id=$1 AND id=$2::bigint RETURNING id) SELECT jsonb_build_object('status','dismissed') FROM updated",&[Some(&tenant),Some(&id.to_string()),Some(&value)])?.map(Value::Object)
        } else {
            let mut row=one(&mut conn,"SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(to_jsonb(q) ORDER BY estimated_savings_cents DESC,id),'[]'::jsonb)) FROM (SELECT id,recommendation_type,title,description,estimated_savings_percent,estimated_savings_cents,COALESCE(estimated_savings_cents,0)::numeric/100 AS estimated_savings_dollars,current_model,suggested_model,evidence,status,created_at FROM cost_recommendations WHERE tenant_id=$1 AND status=$2) q",&[Some(&tenant),Some(&value)])?.ok_or(Error::Unavailable)?;
            Some(row.remove("rows").ok_or(Error::Unavailable)?)
        };
        command(&mut conn, "COMMIT", Transaction::Idle)?;
        Ok::<_, Error>(response)
    })();
    match result {
        Ok(Some(v)) => no_store(Response::json(200, &v)),
        Ok(None) => failure(404, "recommendation_not_found"),
        Err(_) => failure(503, "recommendations_unavailable"),
    }
}
