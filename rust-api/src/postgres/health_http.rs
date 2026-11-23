//! Authenticated, tenant-scoped health-check configuration CRUD.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows},
    execution_rest::{access_failure, failure, no_store},
    health_config::{self, Filter},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/proactive/health-checks";
pub enum Route {
    Collection,
    Detail(String),
}
pub fn route(path: &str) -> Option<Route> {
    if path == PATH {
        return Some(Route::Collection);
    }
    crate::conversations::worker_sync_http::segment(path.strip_prefix(&format!("{PATH}/"))?)
        .map(Route::Detail)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Option<Response> {
    let route = route(request.path())?;
    Some(handle_route(request, identity, services, now, route))
}
fn handle_route(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    route: Route,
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
    let permission = match request.method.as_str() {
        "GET" => "proactive:read",
        "DELETE" => "proactive:delete",
        _ => "proactive:write",
    };
    let input = match build_input(
        &user,
        permission,
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("health_check".into())),
        ]),
        services.roles,
    ) {
        Ok(v) => v,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    let collection = matches!(route, Route::Collection);
    let method = request.method.as_str();
    if !(if collection {
        matches!(method, "GET" | "POST")
    } else {
        matches!(method, "GET" | "PUT" | "DELETE")
    }) {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push((
            "Allow".into(),
            if collection {
                "GET, POST"
            } else {
                "GET, PUT, DELETE"
            }
            .into(),
        ));
        return response;
    }
    let listing = collection && method == "GET";
    if !listing
        && (request.target.contains('?')
            || (matches!(method, "GET" | "DELETE") && !request.body.is_empty()))
    {
        return failure(422, "invalid_health_check_request");
    }
    let filter = if listing {
        match Filter::parse(request) {
            Ok(v) => Some(v),
            Err(()) => return failure(422, "invalid_health_check_filter"),
        }
    } else {
        None
    };
    let fields = if matches!(method, "PUT" | "POST") {
        match health_config::fields(request, method == "POST") {
            Ok(v) => v,
            Err(status) => return failure(status, "invalid_health_check_configuration"),
        }
    } else {
        Default::default()
    };
    let id = match route {
        Route::Detail(id) => id,
        Route::Collection if method == "POST" => match Uuid::generate() {
            Ok(id) => id.hyphenated(),
            Err(_) => return failure(503, "id_unavailable"),
        },
        _ => String::new(),
    };
    let owner = ["user_id", "id", "sub"]
        .iter()
        .find_map(|key| match user.get(*key) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        });
    let config = services.database;
    let result = (|| {
        let mut connection = Session::connect(
            &config.socket,
            &config.user,
            &config.database,
            config.timeout,
        )
        .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let data = if let Some(f) = filter {
            Value::Array(rows(&mut connection,
                "SELECT to_jsonb(h) FROM health_checks h WHERE tenant_id=$1 AND ($2::text IS NULL OR check_type=$2) AND ($3::text IS NULL OR last_status=$3) ORDER BY created_at DESC,id LIMIT $4::integer OFFSET $5::integer",
                &[Some(tenant),f.kind.as_deref(),f.status.as_deref(),Some(&f.limit),Some(&f.offset)])?.into_iter().map(Value::Object).collect())
        } else {
            let row = match method {
                "GET" => one(
                    &mut connection,
                    "SELECT to_jsonb(h) FROM health_checks h WHERE id=$1 AND tenant_id=$2",
                    &[Some(&id), Some(tenant)],
                )?,
                "DELETE" => one(
                    &mut connection,
                    "WITH removed AS (DELETE FROM health_checks WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(removed) FROM removed",
                    &[Some(&id), Some(tenant)],
                )?,
                "POST" => one(
                    &mut connection,
                    include_str!("../../sql/create_health_check.sql"),
                    &[
                        Some(&id),
                        Some(tenant),
                        owner,
                        fields[0].as_deref(),
                        fields[1].as_deref(),
                        fields[2].as_deref(),
                        fields[3].as_deref(),
                        fields[4].as_deref(),
                        fields[5].as_deref(),
                        Some(&now.isoformat()),
                    ],
                )?,
                "PUT" => one(
                    &mut connection,
                    include_str!("../../sql/update_health_check.sql"),
                    &[
                        Some(&id),
                        Some(tenant),
                        fields[0].as_deref(),
                        fields[1].as_deref(),
                        fields[3].as_deref(),
                        fields[4].as_deref(),
                        fields[5].as_deref(),
                        Some(&now.isoformat()),
                    ],
                )?,
                _ => unreachable!(),
            };
            let Some(row) = row else {
                command(&mut connection, "ROLLBACK", Transaction::Idle)?;
                return Ok(None);
            };
            Value::Object(row)
        };
        if json::encode(&data).len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        if method == "GET" {
            command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        } else {
            command(&mut connection, "COMMIT", Transaction::Idle)
                .map_err(|_| Error::OutcomeUnknown)?;
        }
        Ok::<_, Error>(Some(data))
    })();
    match result {
        Ok(None) => failure(404, "health_check_not_found"),
        Ok(Some(_)) if method == "DELETE" => no_store(Response {
            status: 204,
            headers: vec![],
            body: vec![],
        }),
        Ok(Some(data)) if json::encode(&data).len() <= 1024 * 1024 => {
            let mut response = no_store(Response::json(
                if method == "POST" { 201 } else { 200 },
                &data,
            ));
            if method == "POST" {
                response
                    .headers
                    .push(("Location".into(), format!("{PATH}/{id}")));
            }
            response
        }
        Ok(Some(_)) => failure(413, "health_check_response_too_large"),
        Err(Error::Invalid) => failure(413, "health_check_response_too_large"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("health_check_mutation_outcome_unknown".into()),
                ),
                ("health_check_id".into(), Value::String(id)),
            ])),
        )),
        Err(_) => failure(503, "health_checks_unavailable"),
    }
}
