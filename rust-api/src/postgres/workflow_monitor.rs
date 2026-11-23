//! Bounded, tenant-scoped GitHub workflow inspection.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::collections::BTreeSet;
pub const PATH: &str = "/v1/agent/workflows/github-app";
pub const SQL: &str = include_str!("../../sql/github_workflow_monitor.sql");

struct Query {
    repos: Vec<String>,
    limit: i32,
}
impl Query {
    fn parse(request: &Request) -> Result<Self, ()> {
        if !request.body.is_empty() {
            return Err(());
        }
        let mut result = Self {
            repos: vec![],
            limit: 250,
        };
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
            if !seen.insert(key.clone()) || value.chars().any(char::is_control) {
                return Err(());
            }
            match key.as_str() {
                "limit" => result.limit = value.parse::<i32>().map_err(|_| ())?.clamp(1, 1000),
                "repos" if value.len() <= 8192 => {
                    result.repos = value
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                }
                _ => return Err(()),
            }
        }
        if result.repos.len() > 100 {
            return Err(());
        }
        Ok(result)
    }
}

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let (tenant, _) = match authorize(identity, &services, "tasks:read") {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let query = match Query::parse(request) {
        Ok(q) => q,
        Err(()) => return failure(422, "invalid_workflow_filter"),
    };
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        for (sql, tag) in [
            ("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY", "BEGIN"),
            ("SET LOCAL statement_timeout='15s'", "SET"),
        ] {
            let result = connection.query(sql, &[]).map_err(|_| Error::Unavailable)?;
            if result.command != tag || result.transaction != Transaction::InTransaction {
                return Err(Error::Unavailable);
            }
        }
        let repos = json::encode(&Value::Array(
            query.repos.into_iter().map(Value::String).collect(),
        ));
        let limit = query.limit.to_string();
        let now = now.isoformat();
        let mut value = one(
            &mut connection,
            SQL,
            &[Some(&tenant), Some(&repos), Some(&limit), Some(&now)],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut connection, "COMMIT", Transaction::Idle)?;
        enrich(&mut value)?;
        Ok::<_, Error>(Value::Object(value))
    })();
    match result {
        Ok(value) if json::encode(&value).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &value))
        }
        Ok(_) => failure(413, "workflow_response_too_large"),
        Err(_) => failure(503, "workflow_monitor_unavailable"),
    }
}

fn text<'a>(row: &'a Object, key: &str) -> &'a str {
    match row.get(key) {
        Some(Value::String(s)) => s,
        _ => "",
    }
}
fn increment(row: &mut Object, key: &str, count: u64) -> Result<(), Error> {
    let previous = match row.get(key) {
        None => 0,
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Unavailable)?,
        _ => return Err(Error::Unavailable),
    };
    row.insert(
        key.into(),
        Value::from(previous.checked_add(count).ok_or(Error::Unavailable)?),
    );
    Ok(())
}
fn enrich(value: &mut Object) -> Result<(), Error> {
    let Some(Value::Array(counts)) = value.remove("counts") else {
        return Err(Error::Unavailable);
    };
    if counts.len() > 1000 {
        return Err(Error::Unavailable);
    }
    let mut totals = Object::new();
    let mut by_repo = Object::new();
    for row in counts {
        let Value::Object(row) = row else {
            return Err(Error::Unavailable);
        };
        let count = match row.get("count") {
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Unavailable)?,
            _ => return Err(Error::Unavailable),
        };
        let repo = match row.get("repo") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => "unknown",
        };
        let status = text(&row, "status");
        increment(&mut totals, status, count)?;
        let mut repo_counts = match by_repo.remove(repo) {
            Some(Value::Object(o)) => o,
            None => Object::new(),
            _ => return Err(Error::Unavailable),
        };
        increment(&mut repo_counts, status, count)?;
        by_repo.insert(repo.into(), Value::Object(repo_counts));
    }
    let mut routes = Object::new();
    let mut errors = Object::new();
    for (key, error_key) in [
        ("tasks", "error"),
        ("workflows", "errors"),
        ("runs", "last_error"),
    ] {
        let Some(Value::Array(rows)) = value.remove(key) else {
            return Err(Error::Unavailable);
        };
        let mut enriched = Vec::new();
        for row in rows {
            let Value::Object(mut row) = row else {
                return Err(Error::Unavailable);
            };
            let class = classify(text(&row, error_key));
            row.insert("error_class".into(), Value::String(class.into()));
            if key == "tasks" {
                increment(&mut routes, text(&row, "route_state"), 1)?;
                if text(&row, "status") == "failed" || class != "none" {
                    increment(&mut errors, class, 1)?;
                }
            }
            enriched.push(Value::Object(row));
        }
        value.insert(key.into(), Value::Array(enriched));
    }
    value.insert("counts_by_repo".into(), Value::Object(by_repo));
    value.insert("totals".into(), Value::Object(totals));
    value.insert("route_states".into(), Value::Object(routes));
    value.insert("failure_classes".into(), Value::Object(errors));
    Ok(())
}

fn classify(error: &str) -> &'static str {
    let s = error.to_lowercase();
    if s.is_empty() {
        "none"
    } else if s.contains("prompt exceeds max length") || s.contains("code\":\"1261") {
        "prompt_too_long"
    } else if s.contains("z.ai") {
        "provider_zai"
    } else if s.contains("no llm providers available") || s.contains("vault") {
        "provider_unavailable"
    } else if s.contains("remote branch")
        || s.contains("remote ref")
        || (s.contains("branch") && s.contains("not found"))
    {
        "missing_branch"
    } else if s.contains("could not lock config file") || s.contains("credential.helper") {
        "git_workspace_lock"
    } else if s.contains("failed to register cloned workspace") {
        "workspace_registration"
    } else if s.contains("local changes") && s.contains("overwritten") {
        "dirty_workspace"
    } else if s.contains("websocket closed") {
        "realtime_websocket"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filter_bounds_and_error_categories() {
        let request = |target: &str| Request {
            method: "GET".into(),
            target: target.into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        let parsed = Query::parse(&request("/?repos=one%2Frepo,%20two%2Frepo&limit=9999")).unwrap();
        assert_eq!(parsed.repos, vec!["one/repo", "two/repo"]);
        assert_eq!(parsed.limit, 1000);
        for query in [
            "/?limit=x",
            "/?limit=2&limit=3",
            "/?tenant_id=other",
            "/?repos=%00",
        ] {
            assert!(Query::parse(&request(query)).is_err());
        }
        for (error, class) in [
            ("", "none"),
            ("PROMPT exceeds max length", "prompt_too_long"),
            ("z.ai unavailable", "provider_zai"),
            ("Vault inaccessible", "provider_unavailable"),
            ("remote ref missing", "missing_branch"),
            ("credential.helper error", "git_workspace_lock"),
            (
                "failed to register cloned workspace",
                "workspace_registration",
            ),
            ("local changes would be overwritten", "dirty_workspace"),
            ("WebSocket closed", "realtime_websocket"),
            ("other", "other"),
        ] {
            assert_eq!(classify(error), class);
        }
    }
}
