//! Bounded, tenant-scoped Ralph run reads and public response projection.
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
pub const PATH: &str = "/v1/ralph/runs";
pub fn recognizes(path: &str) -> bool {
    path == PATH
        || path
            .strip_prefix("/v1/ralph/runs/")
            .and_then(crate::conversations::worker_sync_http::segment)
            .is_some()
}
pub fn handle(
    r: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let (tenant, _) = match queue_runs::authorize(identity, &services, "ralph:read") {
        Ok(v) => v,
        Err(e) => return e,
    };
    if r.method != "GET" {
        let mut e = failure(405, "method_not_allowed");
        e.headers.push(("Allow".into(), "GET".into()));
        return e;
    }
    let id = if r.path() == PATH {
        None
    } else {
        r.path()
            .strip_prefix("/v1/ralph/runs/")
            .and_then(crate::conversations::worker_sync_http::segment)
    };
    let Some((status, limit)) = query(r, id.is_some()) else {
        return failure(422, "invalid_ralph_query");
    };
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let found = rows(
            &mut c,
            include_str!("../../sql/read_ralph_runs.sql"),
            &[
                Some(&tenant),
                id.as_deref(),
                status.as_deref(),
                Some(&limit.to_string()),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(found)
    })();
    let found = match result {
        Ok(v) => v,
        Err(_) => return failure(503, "ralph_runs_unavailable"),
    };
    if id.is_some() && found.is_empty() {
        return failure(404, "ralph_run_not_found");
    }
    let mut data = Vec::new();
    for record in found {
        if record.get("oversized") == Some(&Value::Bool(true)) {
            return failure(413, "ralph_runs_too_large");
        }
        let Some(public) = project(&record, now) else {
            return failure(503, "invalid_ralph_run");
        };
        data.push(Value::Object(public));
    }
    let value = if id.is_some() {
        data.remove(0)
    } else {
        Value::Array(data)
    };
    if json::encode(&value).len() > 900000 {
        return failure(413, "ralph_runs_too_large");
    }
    no_store(Response::json(200, &value))
}
fn query(r: &Request, single: bool) -> Option<(Option<String>, u64)> {
    if !r.body.is_empty() {
        return None;
    }
    let (mut status, mut limit) = (None, 50);
    let mut seen = std::collections::BTreeSet::new();
    for pair in r
        .target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter(|s| !s.is_empty())
    {
        if single {
            return None;
        }
        let (k, v) = pair.split_once('=')?;
        let decode = crate::conversations::session_listing_http::decode;
        let (k, v) = (decode(k)?, decode(v)?);
        if !seen.insert(k.clone()) {
            return None;
        }
        match k.as_str() {
            "status" if valid_status(&v) => status = Some(v),
            "limit" => {
                limit = v.parse().ok()?;
                if !(1..=200).contains(&limit) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some((status, limit))
}
fn valid_status(s: &str) -> bool {
    matches!(
        s,
        "pending" | "running" | "completed" | "failed" | "cancelled"
    )
}
fn string(o: &Object, k: &str, default: Option<&str>) -> Option<Value> {
    match o.get(k) {
        Some(Value::String(v)) => Some(Value::String(v.clone())),
        None => Some(default.map_or(Value::Null, |v| Value::String(v.into()))),
        Some(Value::Null) if default.is_none() => Some(Value::Null),
        _ => None,
    }
}
fn number(o: &Object, k: &str, default: i64) -> Option<Value> {
    match o.get(k) {
        None => Some(default.into()),
        Some(Value::Number(v)) if v.as_str().parse::<i64>().is_ok() => o.get(k).cloned(),
        _ => None,
    }
}
fn array<'a>(o: &'a Object, k: &str) -> Option<&'a [Value]> {
    match o.get(k) {
        None | Some(Value::Null) => Some(&[]),
        Some(Value::Array(v)) => Some(v),
        _ => None,
    }
}
fn alias(o: &Object, primary: &str, secondary: &str) -> Object {
    let mut copy = o.clone();
    if !copy.contains_key(primary)
        && let Some(v) = o.get(secondary)
    {
        copy.insert(primary.into(), v.clone());
    }
    copy
}
pub(super) fn project(o: &Object, now: &Timestamp) -> Option<Object> {
    let mut out = Object::new();
    for k in ["id", "status", "run_mode"] {
        out.insert(
            k.into(),
            string(
                o,
                k,
                Some(match k {
                    "status" => "pending",
                    "run_mode" => "sequential",
                    _ => "",
                }),
            )?,
        );
    }
    let Value::String(status) = &out["status"] else {
        return None;
    };
    if !valid_status(status) {
        return None;
    }
    for k in ["model", "started_at", "completed_at", "error"] {
        out.insert(k.into(), string(o, k, None)?);
    }
    out.insert("codebase_id".into(), string(o, "workspace_id", None)?);
    out.insert(
        "created_at".into(),
        match o.get("created_at") {
            None | Some(Value::Null) => Value::String(now.isoformat()),
            _ => string(o, "created_at", None)?,
        },
    );
    for (k, d) in [
        ("max_iterations", 10),
        ("current_iteration", 0),
        ("max_parallel", 3),
    ] {
        out.insert(k.into(), number(o, k, d)?);
    }
    let Value::Object(prd) = o.get("prd")? else {
        return None;
    };
    let prd = alias(
        &alias(prd, "branchName", "branch_name"),
        "userStories",
        "user_stories",
    );
    let mut public_prd = Object::new();
    for k in ["project", "branchName", "description"] {
        public_prd.insert(k.into(), string(&prd, k, Some(""))?);
    }
    let mut stories = Vec::new();
    for value in array(&prd, "userStories")? {
        let Value::Object(story) = value else {
            return None;
        };
        let story = alias(story, "acceptanceCriteria", "acceptance_criteria");
        let mut public = Object::new();
        for k in ["id", "title", "description"] {
            public.insert(k.into(), string(&story, k, Some(""))?);
        }
        public.insert("priority".into(), number(&story, "priority", 1)?);
        let criteria = array(&story, "acceptanceCriteria")?;
        if criteria.iter().any(|v| !matches!(v, Value::String(_))) {
            return None;
        }
        public.insert("acceptanceCriteria".into(), Value::Array(criteria.to_vec()));
        stories.push(Value::Object(public));
    }
    public_prd.insert("userStories".into(), Value::Array(stories));
    out.insert("prd".into(), Value::Object(public_prd));
    let mut results = Vec::new();
    for value in array(o, "story_results")? {
        let Value::Object(story) = value else {
            return None;
        };
        let mut public = Object::new();
        public.insert("story_id".into(), string(story, "story_id", Some(""))?);
        let status = string(story, "status", Some("pending"))?;
        let Value::String(s) = &status else {
            return None;
        };
        if !matches!(
            s.as_str(),
            "pending" | "running" | "passed" | "failed" | "skipped"
        ) {
            return None;
        }
        public.insert("status".into(), status);
        public.insert("iteration".into(), number(story, "iteration", 1)?);
        for k in ["task_id", "result", "error", "started_at", "completed_at"] {
            public.insert(k.into(), string(story, k, None)?);
        }
        results.push(Value::Object(public));
    }
    out.insert("story_results".into(), Value::Array(results));
    let logs = array(o, "logs")?;
    if logs.iter().any(|v| !matches!(v, Value::Object(_))) {
        return None;
    }
    out.insert("logs".into(), Value::Array(logs.to_vec()));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projection_preserves_public_fields_and_normalizes_aliases() {
        let Value::Object(record)=json::parse(r#"{"id":"run","tenant_id":"private","workspace_id":"workspace","prd":{"project":"P","branch_name":"main","user_stories":[{"id":"s","acceptance_criteria":["test"],"private":"secret"}]},"story_results":[{"story_id":"s","status":"passed","extra":"private"}],"logs":[{"message":"done"}]}"#).unwrap()else{panic!()};
        let now = Timestamp::now_naive_utc().unwrap();
        let result = project(&record, &now).unwrap();
        assert_eq!(result["codebase_id"], Value::String("workspace".into()));
        assert!(!result.contains_key("workspace_id"));
        assert!(!result.contains_key("tenant_id"));
        let Value::Object(prd) = &result["prd"] else {
            panic!()
        };
        assert_eq!(prd["branchName"], Value::String("main".into()));
        let Value::Array(stories) = &prd["userStories"] else {
            panic!()
        };
        let Value::Object(story) = &stories[0] else {
            panic!()
        };
        assert_eq!(story["priority"], Value::from(1i64));
        assert!(!story.contains_key("private"));
        assert_eq!(
            story["acceptanceCriteria"],
            Value::Array(vec![Value::String("test".into())])
        );
        let Value::Array(results) = &result["story_results"] else {
            panic!()
        };
        let Value::Object(story) = &results[0] else {
            panic!()
        };
        assert_eq!(story["iteration"], Value::from(1i64));
        assert!(!story.contains_key("extra"));
        assert_eq!(result["created_at"], Value::String(now.isoformat()));
        for (field, value) in [
            ("status", Value::String("invalid".into())),
            ("logs", Value::String("bad".into())),
            ("max_parallel", Value::String("three".into())),
        ] {
            let mut bad = record.clone();
            bad.insert(field.into(), value);
            assert!(project(&bad, &now).is_none());
        }
    }
}
