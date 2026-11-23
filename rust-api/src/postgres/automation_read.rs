//! Automation task history; run ownership and task tenancy must both match.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub const PATH: &str = "/v1/automation/tasks";
pub fn recognizes(path: &str) -> bool {
    path == PATH || path.starts_with("/v1/automation/tasks/")
}
const SELECT: &str = "SELECT t.id AS task_id,t.title,t.prompt AS description,r.id AS run_id,r.status,r.created_at,r.started_at,r.completed_at,r.runtime_seconds,r.result_summary,r.last_error AS error,t.model FROM task_runs r JOIN tasks t ON t.id=r.task_id AND t.tenant_id=r.tenant_id WHERE r.tenant_id=$1 AND r.user_id=$2";
#[derive(Debug)]
struct Query {
    id: Option<String>,
    status: Option<String>,
    limit: u32,
    offset: u32,
}
fn known_status(s: &str) -> bool {
    matches!(
        s,
        "queued" | "running" | "needs_input" | "completed" | "failed" | "cancelled"
    )
}
impl Query {
    fn parse(r: &Request) -> Option<Self> {
        if !r.body.is_empty() {
            return None;
        }
        let mut q = Self {
            id: if r.path() == PATH {
                None
            } else {
                Some(crate::conversations::worker_sync_http::segment(
                    r.path().strip_prefix("/v1/automation/tasks/")?,
                )?)
            },
            status: None,
            limit: 50,
            offset: 0,
        };
        if let Some((_, tail)) = r.target.split_once('?') {
            if q.id.is_some() {
                return None;
            }
            let mut seen = BTreeSet::new();
            for pair in tail.split('&').filter(|s| !s.is_empty()) {
                let (k, v) = pair.split_once('=')?;
                let decode = crate::conversations::session_listing_http::decode;
                let k = decode(k)?;
                let v = decode(v)?;
                if !seen.insert(k.clone()) {
                    return None;
                }
                match k.as_str() {
                    "status" if known_status(&v) => q.status = Some(v),
                    "limit" => {
                        q.limit = v.parse().ok()?;
                        if !(1..=200).contains(&q.limit) {
                            return None;
                        }
                    }
                    "offset" => {
                        q.offset = v.parse().ok()?;
                        if q.offset > 1_000_000 {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
        }
        Some(q)
    }
}
#[derive(Default)]
struct Limiter(BTreeMap<(String, String), VecDeque<Instant>>);
struct Rate {
    remaining: usize,
    wait: u64,
    allowed: bool,
}
impl Limiter {
    fn check(&mut self, tenant: &str, user: &str, now: Instant) -> Option<Rate> {
        self.0.retain(|_, v| {
            while v
                .front()
                .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
            {
                v.pop_front();
            }
            !v.is_empty()
        });
        let key = (tenant.to_owned(), user.to_owned());
        if !self.0.contains_key(&key) && self.0.len() >= 4096 {
            return None;
        }
        let queue = self.0.entry(key).or_default();
        let allowed = queue.len() < 60;
        if allowed {
            queue.push_back(now);
        }
        let wait = queue
            .front()
            .map_or(60, |t| 60 - now.duration_since(*t).as_secs());
        Some(Rate {
            remaining: 60 - queue.len(),
            wait,
            allowed,
        })
    }
}
static LIMITER: LazyLock<Mutex<Limiter>> = LazyLock::new(|| Mutex::new(Limiter::default()));
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let (tenant, user) = match super::queue_runs::authorize(identity, &services, "tasks:read") {
        Ok(s) => s,
        Err(r) => return r,
    };
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    let Some(query) = Query::parse(request) else {
        return failure(422, "invalid_automation_query");
    };
    limited(&tenant, &user, || read(&query, &tenant, &user, services))
}
pub(super) fn limited(tenant: &str, user: &str, action: impl FnOnce() -> Response) -> Response {
    let Some(rate) = LIMITER
        .lock()
        .ok()
        .and_then(|mut l| l.check(tenant, user, Instant::now()))
    else {
        return failure(503, "rate_limiter_unavailable");
    };
    let mut response = if rate.allowed {
        action()
    } else {
        failure(429, "rate_limit_exceeded")
    };
    response.headers.extend([
        ("X-RateLimit-Limit".into(), "60".into()),
        ("X-RateLimit-Remaining".into(), rate.remaining.to_string()),
        (
            "X-RateLimit-Reset".into(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .saturating_add(rate.wait)
                .to_string(),
        ),
    ]);
    if !rate.allowed {
        response
            .headers
            .push(("Retry-After".into(), rate.wait.to_string()));
    }
    response
}
fn read(q: &Query, tenant: &str, user: &str, services: Services<'_>) -> Response {
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let configured = c
            .query(
                "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY",
                &[],
            )
            .map_err(|_| Error::Unavailable)?;
        if configured.command != "SET" || configured.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(tenant)],
        )?;
        let result = if let Some(id) = &q.id {
            // The most recent run owned by this subject; ties are deterministic.
            let select = SELECT.replace("r.created_at,", "t.created_at,");
            let sql = format!(
                "SELECT to_jsonb(v) FROM ({select} AND t.id=$3 ORDER BY r.created_at DESC,r.id DESC LIMIT 1) v"
            );
            let Some(row) = one(&mut c, &sql, &[Some(tenant), Some(user), Some(id)])? else {
                return Ok(None);
            };
            project(row)?
        } else {
            let filter = " AND ($3::text IS NULL OR r.status=$3)";
            let count =
                format!("SELECT jsonb_build_object('total',count(*)) FROM ({SELECT}{filter}) v");
            let total = one(
                &mut c,
                &count,
                &[Some(tenant), Some(user), q.status.as_deref()],
            )?
            .ok_or(Error::Unavailable)?
            .get("total")
            .cloned()
            .ok_or(Error::Unavailable)?;
            let sql = format!(
                "SELECT to_jsonb(v) FROM ({SELECT}{filter} ORDER BY r.created_at DESC,r.id DESC LIMIT $4::integer OFFSET $5::integer) v"
            );
            let tasks = rows(
                &mut c,
                &sql,
                &[
                    Some(tenant),
                    Some(user),
                    q.status.as_deref(),
                    Some(&q.limit.to_string()),
                    Some(&q.offset.to_string()),
                ],
            )?
            .into_iter()
            .map(project)
            .collect::<Result<Vec<_>, _>>()?;
            Value::Object(Object::from([
                ("tasks".into(), Value::Array(tasks)),
                ("total".into(), total),
                ("limit".into(), Value::from(u64::from(q.limit))),
                ("offset".into(), Value::from(u64::from(q.offset))),
            ]))
        };
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(Some(result))
    })();
    match result {
        Ok(Some(v)) if crate::json::encode(&v).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &v))
        }
        Ok(Some(_)) => failure(413, "automation_page_too_large"),
        Ok(None) => failure(404, "task_not_found"),
        Err(_) => failure(503, "automation_unavailable"),
    }
}
fn project(mut row: Object) -> Result<Value, Error> {
    for key in ["created_at", "started_at", "completed_at"] {
        if let Some(value) = row.get(key).filter(|v| **v != Value::Null) {
            let date = Timestamp::from_value(value).map_err(|_| Error::Unavailable)?;
            row.insert(key.into(), Value::String(date.isoformat()));
        }
    }
    if !matches!(row.get("status"),Some(Value::String(s)) if known_status(s)) {
        row.insert("status".into(), Value::String("queued".into()));
    }
    Ok(Value::Object(row))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_queries() {
        let request = |s: &str| Request {
            method: "GET".into(),
            target: s.into(),
            body: vec![],
            headers: vec![],
            trailers: vec![],
        };
        assert_eq!(Query::parse(&request(PATH)).unwrap().limit, 50);
        assert_eq!(
            Query::parse(&request(&format!("{PATH}/task%2D1")))
                .unwrap()
                .id
                .as_deref(),
            Some("task-1")
        );
        for tail in [
            "?limit=0",
            "?limit=201",
            "?offset=1000001",
            "?status=pending",
            "?limit=1&limit=2",
            "?tenant_id=other",
            "/task?limit=1",
            "/a/b",
        ] {
            assert!(
                Query::parse(&request(&format!("{PATH}{tail}"))).is_none(),
                "{tail}"
            );
        }
    }
    #[test]
    fn rate_limit_is_per_verified_subject_bounded_and_expires() {
        let mut l = Limiter::default();
        let now = Instant::now();
        for n in 0..60 {
            let r = l.check("tenant", "user", now).unwrap();
            assert!(r.allowed);
            assert_eq!(r.remaining, 59 - n);
        }
        assert!(!l.check("tenant", "user", now).unwrap().allowed);
        assert!(l.check("other", "user", now).unwrap().allowed);
        assert!(l.check("tenant", "other", now).unwrap().allowed);
        assert!(
            l.check("tenant", "user", now + Duration::from_secs(60))
                .unwrap()
                .allowed
        );
        let mut l = Limiter::default();
        for n in 0..4096 {
            assert!(l.check("tenant", &n.to_string(), now).is_some());
        }
        assert!(l.check("extra", "user", now).is_none());
        assert!(
            l.check("extra", "user", now + Duration::from_secs(60))
                .is_some()
        );
    }
}
