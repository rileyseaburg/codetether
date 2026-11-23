//! Tenant-scoped rule inspection and execution history.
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
    Detail(String),
    Runs(String),
}
pub fn route(path: &str) -> Option<Route> {
    if path == "/v1/proactive/rules" {
        return Some(Route::Collection);
    }
    let suffix = path.strip_prefix("/v1/proactive/rules/")?;
    let segment = crate::conversations::worker_sync_http::segment;
    if let Some(id) = suffix.strip_suffix("/runs") {
        segment(id).map(Route::Runs)
    } else {
        segment(suffix).map(Route::Detail)
    }
}
struct Filter {
    limit: String,
    offset: String,
    kind: Option<String>,
    enabled: Option<String>,
    status: Option<String>,
}
impl Filter {
    fn parse(request: &Request, route: &Route) -> Result<Self, ()> {
        if !request.body.is_empty()
            || (matches!(route, Route::Detail(_)) && request.target.contains('?'))
        {
            return Err(());
        }
        let mut result = Self {
            limit: "50".into(),
            offset: "0".into(),
            kind: None,
            enabled: None,
            status: None,
        };
        let mut seen = BTreeSet::new();
        for part in request
            .target
            .split_once('?')
            .map_or("", |(_, q)| q)
            .split('&')
            .filter(|s| !s.is_empty())
        {
            let (key, value) = part.split_once('=').ok_or(())?;
            let decode = crate::conversations::session_listing_http::decode;
            let key = decode(key).ok_or(())?;
            let value = decode(value).ok_or(())?;
            if !seen.insert(key.clone()) || value.contains('\0') {
                return Err(());
            }
            match key.as_str() {
                "limit" | "offset" => {
                    let n = value.parse::<i32>().map_err(|_| ())?;
                    if n < 0 || (key == "limit" && !(1..=200).contains(&n)) {
                        return Err(());
                    }
                    if key == "limit" {
                        result.limit = n.to_string();
                    } else {
                        result.offset = n.to_string();
                    }
                }
                "trigger_type"
                    if matches!(route, Route::Collection)
                        && matches!(value.as_str(), "event" | "cron" | "threshold") =>
                {
                    result.kind = Some(value)
                }
                "enabled"
                    if matches!(route, Route::Collection)
                        && matches!(value.as_str(), "true" | "false") =>
                {
                    result.enabled = Some(value)
                }
                "status"
                    if matches!(route, Route::Runs(_))
                        && matches!(
                            value.as_str(),
                            "triggered" | "task_created" | "failed" | "cooldown_skipped"
                        ) =>
                {
                    result.status = Some(value)
                }
                _ => return Err(()),
            }
        }
        Ok(result)
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &crate::timestamp::Timestamp,
) -> Option<Response> {
    let route = route(request.path())?;
    Some(handle_route(request, identity, services, route, now))
}
fn handle_route(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    route: Route,
    now: &crate::timestamp::Timestamp,
) -> Response {
    let user = match identity.verify() {
        Ok(u) => u,
        Err(e) => return access_failure(e),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return failure(403, "tenant_required");
    };
    let input = match build_input(
        &user,
        match request.method.as_str() {
            "GET" => "proactive:read",
            "DELETE" => "proactive:delete",
            _ => "proactive:write",
        },
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("agent_rule".into())),
        ]),
        services.roles,
    ) {
        Ok(i) => i,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    if request.method == "POST" && matches!(route, Route::Collection) {
        return super::rule_mutation::handle(request, &user, services, "", now);
    }
    if matches!(request.method.as_str(), "PUT" | "DELETE")
        && let Route::Detail(id) = &route
    {
        return super::rule_mutation::handle(request, &user, services, id, now);
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push((
            "Allow".into(),
            if matches!(route, Route::Detail(_)) {
                "GET, PUT, DELETE"
            } else if matches!(route, Route::Collection) {
                "GET, POST"
            } else {
                "GET"
            }
            .into(),
        ));
        return response;
    }
    let filter = match Filter::parse(request, &route) {
        Ok(f) => f,
        Err(()) => return failure(422, "invalid_rule_filter"),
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
        let value=match route{
            Route::Collection=>Some(Value::Array(rows(&mut connection,
                "SELECT to_jsonb(r) FROM agent_rules r WHERE tenant_id=$1 AND ($2::text IS NULL OR trigger_type=$2) AND ($3::boolean IS NULL OR enabled=$3::boolean) ORDER BY created_at DESC,id LIMIT $4::integer OFFSET $5::integer",
                &[Some(tenant),filter.kind.as_deref(),filter.enabled.as_deref(),Some(&filter.limit),Some(&filter.offset)])?.into_iter().map(Value::Object).collect())),
            Route::Detail(id)=>one(&mut connection,"SELECT to_jsonb(r) FROM agent_rules r WHERE id=$1 AND tenant_id=$2",&[Some(&id),Some(tenant)])?.map(Value::Object),
            Route::Runs(id)=>{
                if one(&mut connection,"SELECT jsonb_build_object('id',id) FROM agent_rules WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(&id),Some(tenant)])?.is_none(){None}
                else{Some(Value::Array(rows(&mut connection,
                    "SELECT to_jsonb(r) FROM agent_rule_runs r WHERE rule_id=$1 AND tenant_id=$2 AND ($3::text IS NULL OR status=$3) ORDER BY started_at DESC,id LIMIT $4::integer OFFSET $5::integer",
                    &[Some(&id),Some(tenant),filter.status.as_deref(),Some(&filter.limit),Some(&filter.offset)])?.into_iter().map(Value::Object).collect()))}
            }
        };
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(Some(value)) if json::encode(&value).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &value))
        }
        Ok(Some(_)) => failure(413, "rule_page_too_large"),
        Ok(None) => failure(404, "rule_not_found"),
        Err(_) => failure(503, "rules_unavailable"),
    }
}
