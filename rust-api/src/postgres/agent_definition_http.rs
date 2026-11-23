//! Tenant-scoped agent definitions and the framework's builtin catalog.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
use std::collections::BTreeSet;
pub enum Route {
    Collection,
    Worker(String),
    Detail(String),
    Mutation(String, String),
}
pub fn route(path: &str) -> Option<Route> {
    let segment = crate::conversations::worker_sync_http::segment;
    if path == "/v1/agent/agents" {
        return Some(Route::Collection);
    }
    if let Some(id) = path.strip_prefix("/v1/agent/agents/") {
        return segment(id).map(Route::Detail);
    }
    if let Some(rest) = path.strip_prefix("/v1/agent/workers/")
        && let Some((worker, id)) = rest.split_once("/agents/")
    {
        return Some(Route::Mutation(segment(worker)?, segment(id)?));
    }
    segment(
        path.strip_prefix("/v1/agent/workers/")?
            .strip_suffix("/agents")?,
    )
    .map(Route::Worker)
}
fn builtins() -> Vec<Value> {
    [
        (
            "build",
            "Full access agent for development work",
            "primary",
            100,
        ),
        (
            "plan",
            "Read-only agent for analysis and code exploration",
            "primary",
            50,
        ),
        ("coder", "Code writing focused agent", "primary", 100),
        (
            "explore",
            "Fast agent for workspace search and exploration",
            "subagent",
            20,
        ),
        (
            "forage",
            "OKR-governed autonomous opportunity scanner/executor",
            "primary",
            200,
        ),
        (
            "swarm",
            "Parallel sub-agents for complex tasks",
            "primary",
            200,
        ),
    ]
    .into_iter()
    .map(|(name, description, mode, steps)| {
        Value::Object(Object::from([
            ("id".into(), Value::String(format!("builtin-{name}"))),
            ("name".into(), Value::String(name.into())),
            ("description".into(), Value::String(description.into())),
            ("mode".into(), Value::String(mode.into())),
            ("native".into(), Value::Bool(true)),
            ("hidden".into(), Value::Bool(false)),
            ("model".into(), Value::Null),
            ("temperature".into(), Value::Null),
            ("top_p".into(), Value::Null),
            ("max_steps".into(), Value::from(i64::from(steps))),
            ("system_prompt".into(), Value::Null),
            ("worker_id".into(), Value::Null),
        ]))
    })
    .collect()
}
struct Filter {
    worker: Option<String>,
    builtin: bool,
    limit: usize,
    offset: usize,
}
impl Filter {
    fn parse(request: &Request, route: &Route) -> Result<Self, ()> {
        if !request.body.is_empty()
            || (matches!(route, Route::Detail(_)) && request.target.contains('?'))
        {
            return Err(());
        }
        let mut filter = Self {
            worker: match route {
                Route::Worker(id) => Some(id.clone()),
                _ => None,
            },
            builtin: matches!(route, Route::Collection),
            limit: 200,
            offset: 0,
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
            if !seen.insert(key.clone()) {
                return Err(());
            }
            match key.as_str() {
                "include_builtins" if matches!(route, Route::Collection) => {
                    filter.builtin = match value.as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err(()),
                    }
                }
                "worker_id" if matches!(route, Route::Collection) => {
                    if value.is_empty() || value.len() > 1024 || value.contains('\0') {
                        return Err(());
                    }
                    filter.worker = Some(value);
                }
                "limit" => {
                    filter.limit = value.parse().map_err(|_| ())?;
                    if !(1..=200).contains(&filter.limit) {
                        return Err(());
                    }
                }
                "offset" => {
                    filter.offset = value.parse().map_err(|_| ())?;
                    if filter.offset > i32::MAX as usize {
                        return Err(());
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(filter)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &crate::timestamp::Timestamp,
) -> Option<Response> {
    let route = route(request.path())?;
    Some(dispatch(request, identity, services, route, now))
}
fn dispatch(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    route: Route,
    now: &crate::timestamp::Timestamp,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return failure(403, "tenant_required");
    };
    let input = match build_input(
        &user,
        if request.method == "GET" {
            "agent:read"
        } else {
            "agent:write"
        },
        &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    match (&route, request.method.as_str()) {
        (Route::Worker(worker), "POST") => {
            return super::agent_definition_mutation::handle(
                request, &user, services, worker, None, now,
            );
        }
        (Route::Mutation(worker, id), "PUT" | "DELETE") => {
            return super::agent_definition_mutation::handle(
                request,
                &user,
                services,
                worker,
                Some(id),
                now,
            );
        }
        (Route::Collection | Route::Worker(_) | Route::Detail(_), "GET") => (),
        _ => {
            let mut response = failure(405, "method_not_allowed");
            response.headers.push((
                "Allow".into(),
                match route {
                    Route::Worker(_) => "GET, POST",
                    Route::Mutation(_, _) => "PUT, DELETE",
                    _ => "GET",
                }
                .into(),
            ));
            return response;
        }
    }
    let filter = match Filter::parse(request, &route) {
        Ok(filter) => filter,
        Err(()) => return failure(422, "invalid_agent_filter"),
    };
    let result = (|| {
        let config = services.database;
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        if let Some(worker) = &filter.worker
            && one(&mut connection,"SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 FOR SHARE",&[Some(worker),Some(tenant)])?.is_none() {
            return Ok(None);
        }
        let value = if let Route::Detail(id) = route {
            if let Some(builtin) = builtins()
                .into_iter()
                .find(|v| matches!(v,Value::Object(row) if row["id"]==Value::String(id.clone())))
            {
                Some(builtin)
            } else {
                one(&mut connection,
                    "SELECT CASE WHEN octet_length(to_jsonb(a)::text)>1000000 THEN jsonb_build_object('__oversized',true) ELSE to_jsonb(a) END FROM agent_definitions a WHERE id=$2 AND tenant_id=$1 AND (worker_id IS NULL OR EXISTS (SELECT 1 FROM workers w WHERE w.worker_id=a.worker_id AND w.tenant_id=$1))",
                    &[Some(tenant),Some(&id)])?.map(Value::Object)
            }
        } else {
            let base = if filter.builtin {
                builtins()
            } else {
                Vec::new()
            };
            let database_offset = filter.offset.saturating_sub(base.len());
            let mut values: Vec<_> = base
                .into_iter()
                .skip(filter.offset)
                .take(filter.limit)
                .collect();
            let remaining = filter.limit - values.len();
            if remaining > 0 {
                values.extend(rows(&mut connection,
                    "SELECT CASE WHEN sum(octet_length(to_jsonb(a)::text)) OVER ()>1000000 THEN jsonb_build_object('__oversized',true) ELSE to_jsonb(a) END FROM (SELECT d.* FROM agent_definitions d WHERE tenant_id=$1 AND NOT hidden AND ($2::text IS NULL OR worker_id=$2) AND ($3::boolean OR NOT native) AND (worker_id IS NULL OR EXISTS (SELECT 1 FROM workers w WHERE w.worker_id=d.worker_id AND w.tenant_id=$1)) ORDER BY name,id LIMIT $4::integer OFFSET $5::integer) a ORDER BY name,id",
                    &[Some(tenant),filter.worker.as_deref(),Some(if matches!(route,Route::Worker(_)){"true"}else{"false"}),Some(&remaining.to_string()),Some(&database_offset.to_string())])?.into_iter().map(Value::Object));
            }
            Some(Value::Array(values))
        };
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    fn oversized(value: &Value) -> bool {
        match value {
            Value::Object(o) => o.get("__oversized") == Some(&Value::Bool(true)),
            Value::Array(a) => a.iter().any(oversized),
            _ => false,
        }
    }
    match result {
        Ok(Some(value)) if !oversized(&value) && json::encode(&value).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &value))
        }
        Ok(Some(_)) => failure(413, "agent_response_too_large"),
        Ok(None) => failure(404, "agent_or_worker_not_found"),
        Err(_) => failure(503, "agent_definitions_unavailable"),
    }
}
