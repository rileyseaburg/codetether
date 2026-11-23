//! Durable, tenant-scoped monitor reads. Cache selection is retained as an
//! ordering compatibility option; both modes read committed PostgreSQL data.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
use std::collections::BTreeSet;
const MESSAGES: &str = "/v1/monitor/messages";
const SEARCH: &str = "/v1/monitor/messages/search";
const COUNT: &str = "/v1/monitor/messages/count";
const STATS: &str = "/v1/monitor/stats";
const AGENTS: &str = "/v1/monitor/agents";
pub fn recognizes(path: &str) -> bool {
    matches!(path, MESSAGES | SEARCH | COUNT | STATS | AGENTS)
}
struct Query {
    limit: usize,
    kind: Option<String>,
    search: Option<String>,
    cache: bool,
}
impl Query {
    fn parse(request: &Request) -> Option<Self> {
        if !request.body.is_empty()
            || request.target.len() > 16384
            || (matches!(request.path(), STATS | AGENTS) && request.target != request.path())
        {
            return None;
        }
        let mut result = Self {
            limit: 100,
            kind: None,
            search: None,
            cache: true,
        };
        let mut seen = BTreeSet::new();
        let decode = crate::conversations::session_listing_http::decode;
        for pair in request
            .target
            .split_once('?')
            .map_or("", |(_, q)| q)
            .split('&')
            .filter(|s| !s.is_empty())
        {
            let (key, value) = pair.split_once('=')?;
            let key = decode(key)?;
            let value = decode(value)?;
            if !seen.insert(key.clone()) || value.chars().any(char::is_control) {
                return None;
            }
            match key.as_str() {
                "limit" if request.path() != COUNT => {
                    result.limit = value.parse().ok()?;
                    if !(1..=1000).contains(&result.limit) {
                        return None;
                    }
                }
                "type" if request.path() != SEARCH && value.len() <= 64 => {
                    result.kind = if value.is_empty() { None } else { Some(value) }
                }
                "q" if request.path() == SEARCH && value.len() <= 4096 => {
                    result.search = Some(value)
                }
                "use_cache" if request.path() == MESSAGES => {
                    result.cache = match value.as_str() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        if request.path() == SEARCH && result.search.is_none() {
            return None;
        }
        Some(result)
    }
}
pub(super) fn authorize(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    action: &str,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let Some(Value::String(tenant)) = user.get("tenant_id") else {
        return Err(Error::Forbidden);
    };
    if tenant.is_empty() || tenant.len() > 1024 {
        return Err(Error::Forbidden);
    }
    let input = build_input(
        &user,
        action,
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("monitor".into())),
        ]),
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    let Some(Value::Object(subject)) = input.get("user") else {
        return Err(Error::Forbidden);
    };
    let Some(Value::String(id)) = subject.get("user_id") else {
        return Err(Error::Forbidden);
    };
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok((tenant.clone(), id.clone()))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let result = (|| -> Result<Response, Error> {
        let scope = authorize(identity, &services, "monitor:read")?;
        if !recognizes(request.path()) {
            return Ok(failure(404, "not_found"));
        }
        if request.method != "GET" {
            let mut r = failure(405, "method_not_allowed");
            r.headers.push(("Allow".into(), "GET".into()));
            return Ok(r);
        }
        let query = Query::parse(request).ok_or(Error::Invalid)?;
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        conn.batch("SET LOCAL statement_timeout='15s'")
            .map_err(|_| Error::Unavailable)?;
        let owner = one(
            &mut conn,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR SHARE",
            &[Some(&scope.0)],
        )?;
        if owner.is_none() {
            return Ok(failure(404, "tenant_not_found"));
        }
        let body = if request.path() == STATS {
            Value::Object(
                one(
                    &mut conn,
                    include_str!("../../sql/monitor_stats.sql"),
                    &[Some(&scope.0)],
                )?
                .ok_or(Error::Unavailable)?,
            )
        } else if request.path() == AGENTS {
            let agents = rows(
                &mut conn,
                "SELECT to_jsonb(m)-'tenant_id' FROM monitor_agents m WHERE tenant_id=$1 ORDER BY id COLLATE \"C\" LIMIT 1001",
                &[Some(&scope.0)],
            )?;
            if agents.len() > 1000
                || agents
                    .iter()
                    .map(|a| json::encode(&Value::Object(a.clone())).len())
                    .sum::<usize>()
                    > 2097152
            {
                return Err(Error::Unavailable);
            }
            Value::Array(agents.into_iter().map(Value::Object).collect())
        } else if request.path() == COUNT {
            let count=one(&mut conn,"SELECT jsonb_build_object('total',count(*),'type_filter',$2::text) FROM monitor_messages WHERE tenant_id=$1 AND ($2::text IS NULL OR type=$2)",&[Some(&scope.0),query.kind.as_deref()])?.ok_or(Error::Unavailable)?;
            Value::Object(count)
        } else {
            let mut entries = rows(
                &mut conn,
                "WITH selected AS (SELECT to_jsonb(m)-'tenant_id'-'cursor' AS body,timestamp,cursor FROM monitor_messages m WHERE tenant_id=$1 AND ($2::text IS NULL OR type=$2) AND ($3::text IS NULL OR strpos(lower(content),lower($3))>0 OR strpos(lower(agent_name),lower($3))>0 OR strpos(lower(metadata::text),lower($3))>0) ORDER BY timestamp DESC NULLS LAST,cursor DESC LIMIT $4::integer) SELECT CASE WHEN octet_length(body::text)>2097152 THEN jsonb_build_object('__oversized',true) ELSE body END FROM selected ORDER BY timestamp DESC NULLS LAST,cursor DESC",
                &[
                    Some(&scope.0),
                    query.kind.as_deref(),
                    query.search.as_deref(),
                    Some(&query.limit.to_string()),
                ],
            )?;
            let mut bytes = 0;
            for entry in &entries {
                bytes += json::encode(&Value::Object(entry.clone())).len();
                if bytes > 2097152 || entry.get("__oversized") == Some(&Value::Bool(true)) {
                    return Err(Error::Unavailable);
                }
            }
            if request.path() == MESSAGES && query.cache {
                entries.reverse();
            }
            let count = entries.len();
            let items = Value::Array(entries.into_iter().map(Value::Object).collect());
            if let Some(search) = query.search {
                Value::Object(Object::from([
                    ("query".into(), Value::String(search)),
                    ("results".into(), items),
                    ("count".into(), Value::from(count as i64)),
                ]))
            } else {
                items
            }
        };
        if authorize(identity, &services, "monitor:read")? != scope {
            return Err(Error::Forbidden);
        }
        command(&mut conn, "ROLLBACK", Transaction::Idle)?;
        Ok(no_store(Response::json(200, &body)))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_monitor_query"),
        Err(Error::Forbidden) => failure(403, "monitor_forbidden"),
        Err(_) => failure(503, "monitor_unavailable"),
    }
}
