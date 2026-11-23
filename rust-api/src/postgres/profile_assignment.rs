//! Assign tenant-visible personas to tenant-owned workers, after OPA authorization.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub fn route(path: &str) -> Option<String> {
    let raw = path
        .strip_prefix("/v1/agent/workers/")?
        .strip_suffix("/profile")?;
    crate::conversations::worker_sync_http::segment(raw)
}
fn profile(request: &Request) -> Result<Option<String>, u16> {
    if request.target.contains('?') {
        return Err(422);
    }
    if request.body.len() > 8192 {
        return Err(413);
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(415);
    }
    let Value::Object(body) = json::parse(std::str::from_utf8(&request.body).map_err(|_| 422_u16)?)
        .map_err(|_| 422_u16)?
    else {
        return Err(422);
    };
    if body.len() != 1 {
        return Err(422);
    }
    match body.get("profile_id") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.is_empty() && id.len() <= 1024 && !id.contains('\0') => {
            Ok(Some(id.clone()))
        }
        _ => Err(422),
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Option<Response> {
    let worker = route(request.path())?;
    Some(assign(request, identity, services, &worker))
}
fn assign(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    worker: &str,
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
        "workers:write",
        &Object::from([
            ("tenant_id".into(), Value::String(tenant.clone())),
            ("type".into(), Value::String("worker".into())),
            ("id".into(), Value::String(worker.into())),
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
    if request.method != "POST" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "POST".into()));
        return response;
    }
    let profile = match profile(request) {
        Ok(profile) => profile,
        Err(status) => return failure(status, "invalid_profile_assignment"),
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
        // Lock the profile before the worker, matching profile deletion and
        // its ON DELETE SET NULL update of referring workers.
        if let Some(profile) = profile.as_deref()
            && one(&mut connection,
                "SELECT jsonb_build_object('id',id) FROM worker_profiles WHERE id=$1 AND (tenant_id=$2 OR (tenant_id IS NULL AND is_builtin)) FOR SHARE",
                &[Some(profile),Some(tenant)])?.is_none(){return Ok(false);}
        let changed=one(&mut connection,
            "WITH updated AS (UPDATE workers SET profile_id=$3 WHERE worker_id=$1 AND tenant_id=$2 RETURNING worker_id) SELECT to_jsonb(updated) FROM updated",
            &[Some(worker),Some(tenant),profile.as_deref()])?.is_some();
        if !changed {
            return Ok(false);
        }
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok::<_, Error>(true)
    })();
    match result {
        Ok(true) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("worker_id".into(), Value::String(worker.into())),
                (
                    "profile_id".into(),
                    profile.map(Value::String).unwrap_or(Value::Null),
                ),
            ])),
        )),
        Ok(false) => failure(404, "worker_or_profile_not_found"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("profile_assignment_outcome_unknown".into()),
                ),
                ("worker_id".into(), Value::String(worker.into())),
                (
                    "profile_id".into(),
                    profile.map(Value::String).unwrap_or(Value::Null),
                ),
            ])),
        )),
        Err(_) => failure(503, "profile_assignment_unavailable"),
    }
}
