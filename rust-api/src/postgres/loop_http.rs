//! Tenant-scoped loop inspection and human control.
use super::execution_rest::{access_failure, failure, no_store};
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    usage::Config,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    timestamp::Timestamp,
};

pub struct Services<'a> {
    pub database: &'a Config,
    pub opa: &'a Opa,
    pub roles: &'a RoleConfig,
}
pub enum Route {
    Collection,
    Detail(String),
    Iterations(String),
}
pub fn route(path: &str) -> Option<Route> {
    if path == "/v1/proactive/loops" {
        return Some(Route::Collection);
    }
    let rest = path.strip_prefix("/v1/proactive/loops/")?;
    if let Some(id) = rest.strip_suffix("/iterations") {
        return crate::conversations::worker_sync_http::segment(id).map(Route::Iterations);
    }
    crate::conversations::worker_sync_http::segment(rest).map(Route::Detail)
}
pub(super) fn patch(body: &[u8]) -> Result<[Option<String>; 5], ()> {
    if body.len() > 256 * 1024 {
        return Err(());
    }
    let Value::Object(row) =
        json::parse(std::str::from_utf8(body).map_err(|_| ())?).map_err(|_| ())?
    else {
        return Err(());
    };
    let names = [
        "status",
        "iteration_interval_seconds",
        "max_iterations_per_day",
        "daily_cost_ceiling_cents",
        "state",
    ];
    if row.keys().any(|key| !names.contains(&key.as_str())) {
        return Err(());
    }
    let mut result: [Option<String>; 5] = Default::default();
    for (i, name) in names.iter().enumerate() {
        let Some(value) = row.get(*name).filter(|v| **v != Value::Null) else {
            continue;
        };
        result[i] = Some(match (i, value) {
            (0, Value::String(s)) if matches!(s.as_str(), "running" | "paused" | "stopped") => {
                s.clone()
            }
            (1..=3, Value::Number(n)) => {
                let value = n.as_str().parse::<i32>().map_err(|_| ())?;
                let valid = match i {
                    1 => value >= 30,
                    2 => (1..=10000).contains(&value),
                    _ => value >= 0,
                };
                if !valid {
                    return Err(());
                }
                value.to_string()
            }
            (4, Value::Object(_)) => json::encode(value),
            _ => return Err(()),
        });
    }
    if result.iter().all(Option::is_none) {
        return Err(());
    }
    Ok(result)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Option<Response> {
    let route = route(request.path())?;
    let id = match &route {
        Route::Collection => String::new(),
        Route::Detail(id) | Route::Iterations(id) => id.clone(),
    };
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return Some(access_failure(error)),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return Some(failure(403, "tenant_required"));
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
            ("id".into(), Value::String(id.clone())),
            ("type".into(), Value::String("perpetual_loop".into())),
        ]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return Some(failure(401, "invalid_identity")),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return Some(failure(403, "forbidden")),
        Err(_) => return Some(failure(503, "policy_unavailable")),
    }
    if matches!(route, Route::Collection) && request.method == "POST" {
        return Some(super::loop_mutation::create(request, &user, services, now));
    }
    if matches!(route, Route::Detail(_)) && request.method == "DELETE" {
        return Some(super::loop_mutation::delete(
            request,
            services.database,
            tenant,
            &id,
        ));
    }
    if !matches!(route, Route::Detail(_)) {
        return Some(super::loop_listing::handle(
            request,
            services.database,
            tenant,
            route,
        ));
    }
    if !matches!(request.method.as_str(), "GET" | "PUT") {
        let mut response = failure(405, "method_not_allowed");
        response
            .headers
            .push(("Allow".into(), "GET, PUT, DELETE".into()));
        return Some(response);
    }
    if request.target.contains('?') || (request.method == "GET" && !request.body.is_empty()) {
        return Some(failure(422, "invalid_loop_request"));
    }
    let patch = if request.method == "PUT" {
        let types: Vec<_> = request.header_values("content-type").collect();
        if types.len() != 1
            || !std::str::from_utf8(types[0]).is_ok_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            return Some(failure(415, "json_required"));
        }
        match patch(&request.body) {
            Ok(patch) => Some(patch),
            Err(()) => return Some(failure(422, "invalid_loop_update")),
        }
    } else {
        None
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
        let row = if let Some(patch) = patch {
            let row = one(
                &mut connection,
                "WITH changed AS (UPDATE perpetual_loops SET status=COALESCE($3,status),iteration_interval_seconds=COALESCE($4::integer,iteration_interval_seconds),max_iterations_per_day=COALESCE($5::integer,max_iterations_per_day),daily_cost_ceiling_cents=COALESCE($6::integer,daily_cost_ceiling_cents),state=COALESCE($7::jsonb,state),updated_at=$8::timestamptz WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(changed) FROM changed",
                &[
                    Some(&id),
                    Some(tenant),
                    patch[0].as_deref(),
                    patch[1].as_deref(),
                    patch[2].as_deref(),
                    patch[3].as_deref(),
                    patch[4].as_deref(),
                    Some(&now.isoformat()),
                ],
            )?;
            command(&mut connection, "COMMIT", Transaction::Idle)
                .map_err(|_| Error::OutcomeUnknown)?;
            row
        } else {
            let row = one(
                &mut connection,
                "SELECT to_jsonb(l) FROM perpetual_loops l WHERE id=$1 AND tenant_id=$2",
                &[Some(&id), Some(tenant)],
            )?;
            command(&mut connection, "ROLLBACK", Transaction::Idle)?;
            row
        };
        Ok::<_, Error>(row)
    })();
    Some(match result {
        Ok(Some(row)) => no_store(Response::json(200, &response_row(row))),
        Ok(None) => failure(404, "loop_not_found"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("loop_update_outcome_unknown".into()),
                ),
                ("loop_id".into(), Value::String(id)),
            ])),
        )),
        Err(_) => failure(503, "loop_unavailable"),
    })
}

pub(super) fn response_row(mut row: Object) -> Value {
    row.insert(
        "codebase_id".into(),
        row.get("workspace_id").cloned().unwrap_or(Value::Null),
    );
    if !matches!(row.get("state"), Some(Value::Object(_))) {
        row.insert("state".into(), Value::Object(Object::new()));
    }
    // Project the public response; keep internal reset timestamps private.
    let row: Object = row
        .iter()
        .filter(|(key, _)| {
            [
                "id",
                "tenant_id",
                "user_id",
                "persona_slug",
                "codebase_id",
                "status",
                "state",
                "iteration_count",
                "iterations_today",
                "iteration_interval_seconds",
                "max_iterations_per_day",
                "daily_cost_ceiling_cents",
                "cost_today_cents",
                "cost_total_cents",
                "last_iteration_at",
                "last_heartbeat",
                "created_at",
                "updated_at",
            ]
            .contains(&key.as_str())
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Value::Object(row)
}
