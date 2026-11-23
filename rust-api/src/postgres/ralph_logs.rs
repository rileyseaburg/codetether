//! Tenant-scoped Ralph log polling over the existing durable run record.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs,
};
use crate::{
    http::{Request, Response},
    json::Value,
    policy::access::IdentityVerifier,
};
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/ralph/runs/")?
            .strip_suffix("/logs")?,
    )
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, _) = match queue_runs::authorize(identity, &services, "ralph:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let Some(run) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let Some((since, limit)) = query(request) else {
        return failure(422, "invalid_ralph_log_query");
    };
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let record = one(
            &mut c,
            "SELECT CASE WHEN octet_length(COALESCE(logs,'[]'::jsonb)::text)>900000 THEN jsonb_build_object('oversized',true) ELSE jsonb_build_object('logs',COALESCE(logs,'[]'::jsonb)) END FROM ralph_runs WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(&run), Some(&tenant)],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(record)
    })();
    let record = match result {
        Ok(Some(v)) => v,
        Ok(None) => return failure(404, "ralph_run_not_found"),
        Err(_) => return failure(503, "ralph_logs_unavailable"),
    };
    if record.get("oversized") == Some(&Value::Bool(true)) {
        return failure(413, "ralph_logs_too_large");
    }
    let Some(Value::Array(logs)) = record.get("logs") else {
        return failure(503, "invalid_ralph_logs");
    };
    let mut filtered = Vec::new();
    for log in logs {
        let Value::Object(entry) = log else {
            return failure(503, "invalid_ralph_logs");
        };
        let timestamp = match entry.get("timestamp") {
            None => "",
            Some(Value::String(v)) => v,
            _ => return failure(503, "invalid_ralph_logs"),
        };
        if since.as_ref().is_none_or(|s| timestamp > s.as_str()) {
            filtered.push(log.clone());
        }
    }
    let keep = filtered.len().saturating_sub(limit);
    no_store(Response::json(200, &Value::Array(filtered.split_off(keep))))
}
fn query(request: &Request) -> Option<(Option<String>, usize)> {
    if !request.body.is_empty() {
        return None;
    }
    let (mut since, mut limit) = (None, 100);
    let mut seen = std::collections::BTreeSet::new();
    for pair in request
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (k, v) = pair.split_once('=')?;
        let decode = crate::conversations::session_listing_http::decode;
        let (k, v) = (decode(k)?, decode(v)?);
        if !seen.insert(k.clone()) {
            return None;
        }
        match k.as_str() {
            "since" if v.len() <= 128 && !v.chars().any(char::is_control) => {
                if !v.is_empty() {
                    since = Some(v)
                }
            }
            "limit" => {
                limit = v.parse().ok()?;
                if !(1..=1000).contains(&limit) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some((since, limit))
}
