//! Tenant-scoped persona catalog, including explicitly shared builtin profiles.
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

pub fn route(path: &str) -> Option<Option<String>> {
    if path == "/v1/agent/worker-profiles" {
        return Some(None);
    }
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/worker-profiles/")?,
    )
    .map(Some)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &crate::timestamp::Timestamp,
) -> Option<Response> {
    let id = route(request.path())?;
    Some(read(request, identity, services, id.as_deref(), now))
}
fn read(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    id: Option<&str>,
    now: &crate::timestamp::Timestamp,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|value| matches!(value, Value::String(s) if !s.is_empty()))
    else {
        return failure(403, "tenant_required");
    };
    let input = match build_input(
        &user,
        match request.method.as_str() {
            "GET" => "workers:read",
            "DELETE" => "workers:delete",
            _ => "workers:write",
        },
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("worker_profile".into())),
        ]),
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
    if (request.method == "POST" && id.is_none())
        || (matches!(request.method.as_str(), "PATCH" | "DELETE") && id.is_some())
    {
        return super::profile_mutation::handle(request, &user, services, id, now);
    }
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push((
            "Allow".into(),
            if id.is_some() {
                "GET, PATCH, DELETE"
            } else {
                "GET, POST"
            }
            .into(),
        ));
        return response;
    }
    let filter = match Filter::parse(request, id.is_some()) {
        Ok(filter) => filter,
        Err(()) => return failure(422, "invalid_profile_filter"),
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
        let value = if let Some(id) = id {
            one(&mut connection,
                "SELECT CASE WHEN octet_length(to_jsonb(p)::text)>1000000 THEN jsonb_build_object('__oversized_profile',true) ELSE to_jsonb(p) END FROM worker_profiles p WHERE (tenant_id=$1 OR (tenant_id IS NULL AND is_builtin)) AND (id=$2 OR slug=$2) ORDER BY (id=$2) DESC LIMIT 1",
                &[Some(tenant),Some(id)])?.map(Value::Object)
        } else {
            Some(Value::Array(rows(&mut connection,
                "SELECT CASE WHEN sum(octet_length(to_jsonb(p)::text)) OVER ()>1000000 THEN jsonb_build_object('__oversized_profile',true) ELSE to_jsonb(p) END FROM (SELECT * FROM worker_profiles WHERE (tenant_id=$1 OR (tenant_id IS NULL AND is_builtin)) AND (NOT $2::boolean OR is_builtin) ORDER BY is_builtin DESC,name,id LIMIT $3::integer OFFSET $4::integer) p ORDER BY is_builtin DESC,name,id",
                &[Some(tenant),Some(if filter.builtin { "true" } else { "false" }),Some(&filter.limit.to_string()),Some(&filter.offset.to_string())])?
                .into_iter().map(Value::Object).collect()))
        };
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(value)
    })();
    match result {
        Ok(Some(value)) if !oversized(&value) && json::encode(&value).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &value))
        }
        Ok(Some(_)) => failure(413, "profile_response_too_large"),
        Ok(None) => failure(404, "profile_not_found"),
        Err(_) => failure(503, "profiles_unavailable"),
    }
}
struct Filter {
    builtin: bool,
    limit: u32,
    offset: u32,
}
impl Filter {
    fn parse(request: &Request, detail: bool) -> Result<Self, ()> {
        if !request.body.is_empty() || (detail && request.target.contains('?')) {
            return Err(());
        }
        let mut filter = Self {
            builtin: false,
            limit: 200,
            offset: 0,
        };
        let mut seen = BTreeSet::new();
        for pair in request
            .target
            .split_once('?')
            .map_or("", |(_, query)| query)
            .split('&')
            .filter(|pair| !pair.is_empty())
        {
            let (key, value) = pair.split_once('=').ok_or(())?;
            let decode = crate::conversations::session_listing_http::decode;
            let key = decode(key).ok_or(())?;
            let value = decode(value).ok_or(())?;
            if !seen.insert(key.clone()) {
                return Err(());
            }
            match key.as_str() {
                "builtin_only" => {
                    filter.builtin = match value.as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err(()),
                    }
                }
                "limit" => {
                    filter.limit = value.parse().map_err(|_| ())?;
                    if !(1..=200).contains(&filter.limit) {
                        return Err(());
                    }
                }
                "offset" => {
                    filter.offset = value.parse().map_err(|_| ())?;
                    if filter.offset > i32::MAX as u32 {
                        return Err(());
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(filter)
    }
}

fn oversized(value: &Value) -> bool {
    match value {
        Value::Object(row) => row.get("__oversized_profile") == Some(&Value::Bool(true)),
        Value::Array(rows) => rows.iter().any(oversized),
        _ => false,
    }
}
