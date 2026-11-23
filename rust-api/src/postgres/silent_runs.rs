//! Bounded, tenant-scoped monitoring of running executions with stale heartbeats.
use super::{
    Transaction,
    execution_claim::{Error, command, rows, text},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/worker/tasks/silent";

struct Query {
    seconds: u32,
    limit: u32,
    after: String,
}
impl Query {
    fn parse(request: &Request) -> Option<Self> {
        if !request.body.is_empty() {
            return None;
        }
        let mut result = Self {
            seconds: 300,
            limit: 100,
            after: String::new(),
        };
        let mut seen = std::collections::BTreeSet::new();
        if let Some((_, query)) = request.target.split_once('?') {
            for pair in query.split('&') {
                let (key, value) = pair.split_once('=')?;
                let key = crate::conversations::session_listing_http::decode(key)?;
                let value = crate::conversations::session_listing_http::decode(value)?;
                if !seen.insert(key.clone()) {
                    return None;
                }
                match key.as_str() {
                    "silence_seconds" => {
                        result.seconds = value.parse().ok()?;
                        if !(1..=604800).contains(&result.seconds) {
                            return None;
                        }
                    }
                    "limit" => {
                        result.limit = value.parse().ok()?;
                        if !(1..=100).contains(&result.limit) {
                            return None;
                        }
                    }
                    "after" if value.len() <= 1024 && !value.chars().any(char::is_control) => {
                        result.after = value
                    }
                    _ => return None,
                }
            }
        }
        Some(result)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    let user = match identity.verify() {
        Ok(v) => v,
        Err(e) => return access_failure(e),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return failure(403, "tenant_required");
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let Some(query) = Query::parse(request) else {
        return failure(422, "invalid_silent_run_query");
    };
    let authorize = |resource: &Object| -> Result<(), Error> {
        if identity.verify().map_err(|_| Error::Forbidden)? != user {
            return Err(Error::Forbidden);
        }
        let input = build_input(&user, "tasks:read", resource, services.roles)
            .map_err(|_| Error::Forbidden)?;
        match services.opa.evaluate(Rule::Access, &input) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::Forbidden),
            Err(_) => Err(Error::Unavailable),
        }
    };
    let result = (|| {
        let collection = Object::from([
            ("type".into(), Value::String("task".into())),
            ("tenant_id".into(), Value::String(tenant.clone())),
        ]);
        authorize(&collection)?;
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let mut found = rows(
            &mut c,
            include_str!("../../sql/list_silent_runs.sql"),
            &[
                Some(tenant),
                Some(&now.isoformat()),
                Some(&query.seconds.to_string()),
                Some(&query.after),
                Some(&(query.limit + 1).to_string()),
            ],
        )?;
        for row in &found {
            let task = text(row, "task_id")?.ok_or(Error::Unavailable)?;
            authorize(&Object::from([
                ("id".into(), Value::String(task.into())),
                ("tenant_id".into(), Value::String(tenant.clone())),
                ("type".into(), Value::String("task".into())),
            ]))?;
        }
        let more = found.len() > query.limit as usize;
        found.truncate(query.limit as usize);
        let cursor = found
            .last()
            .and_then(|r| r.get("run_id"))
            .cloned()
            .unwrap_or(Value::Null);
        authorize(&collection)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        let page = Value::Object(Object::from([
            ("count".into(), (found.len() as u64).into()),
            (
                "silent_runs".into(),
                Value::Array(found.into_iter().map(Value::Object).collect()),
            ),
            (
                "silence_threshold_seconds".into(),
                u64::from(query.seconds).into(),
            ),
            ("has_more".into(), Value::Bool(more)),
            ("next_cursor".into(), cursor),
        ]));
        if json::encode(&page).len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        Ok(page)
    })();
    match result {
        Ok(page) => no_store(Response::json(200, &page)),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::Invalid) => failure(413, "silent_run_page_too_large"),
        Err(_) => failure(503, "silent_runs_unavailable"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request(target: &str) -> Request {
        Request {
            method: "GET".into(),
            target: target.into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        }
    }
    #[test]
    fn bounds_duplicates_and_unknown_scope_are_rejected() {
        let q = Query::parse(&request(PATH)).unwrap();
        assert_eq!(q.seconds, 300);
        assert_eq!(q.limit, 100);
        for query in [
            "limit=0",
            "limit=101",
            "silence_seconds=0",
            "silence_seconds=604801",
            "limit=1&limit=2",
            "tenant_id=other",
            "after=%00",
            "after=%ff",
            "x=1",
        ] {
            assert!(
                Query::parse(&request(&format!("{PATH}?{query}"))).is_none(),
                "{query}"
            );
        }
        let q = Query::parse(&request(&format!(
            "{PATH}?limit=2&silence_seconds=60&after=run%3A1"
        )))
        .unwrap();
        assert_eq!(q.after, "run:1");
        assert_eq!(q.limit, 2);
        assert_eq!(q.seconds, 60);
    }
}
