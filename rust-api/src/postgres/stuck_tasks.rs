//! Tenant-scoped inspection of long-running tasks; this endpoint never requeues work.
use super::{
    Transaction,
    execution_claim::{Error, command, rows},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/agent/tasks/stuck";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let (tenant, _) = match queue_runs::authorize(identity, &services, "tasks:read") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let Some((timeout, limit, offset)) = query(request) else {
        return failure(422, "invalid_stuck_task_query");
    };
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let data = rows(
            &mut c,
            include_str!("../../sql/stuck_tasks.sql"),
            &[
                Some(&tenant),
                Some(&now.isoformat()),
                Some(&timeout.to_string()),
                Some(&(limit + 1).to_string()),
                Some(&offset.to_string()),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(data)
    })();
    let mut data = match result {
        Ok(v) => v,
        Err(_) => return failure(503, "task_inspection_unavailable"),
    };
    let more = data.len() > limit as usize;
    data.truncate(limit as usize);
    if data
        .iter()
        .any(|v| v.get("oversized") == Some(&Value::Bool(true)))
    {
        return failure(413, "task_page_too_large");
    }
    let body = Value::Object(Object::from([
        ("timeout_seconds".into(), timeout.into()),
        ("count".into(), (data.len() as u64).into()),
        ("limit".into(), limit.into()),
        ("offset".into(), offset.into()),
        ("has_more".into(), Value::Bool(more)),
        (
            "tasks".into(),
            Value::Array(data.into_iter().map(Value::Object).collect()),
        ),
    ]));
    if json::encode(&body).len() > 900_000 {
        return failure(413, "task_page_too_large");
    }
    no_store(Response::json(200, &body))
}
fn query(r: &Request) -> Option<(u64, u64, u64)> {
    if !r.body.is_empty() {
        return None;
    }
    let (mut timeout, mut limit, mut offset) = (300, 100, 0);
    let mut seen = std::collections::BTreeSet::new();
    for pair in r
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        let (k, v) = pair.split_once('=')?;
        let decode = crate::conversations::session_listing_http::decode;
        let k = decode(k)?;
        let v = decode(v)?.parse::<u64>().ok()?;
        if !seen.insert(k.clone()) {
            return None;
        }
        match k.as_str() {
            "timeout_seconds" if (1..=604800).contains(&v) => timeout = v,
            "limit" if (1..=200).contains(&v) => limit = v,
            "offset" if v <= 1_000_000 => offset = v,
            _ => return None,
        }
    }
    Some((timeout, limit, offset))
}
