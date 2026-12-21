use super::{
    execution_claim::Error,
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs, tenant_stop,
};
use crate::{
    http::{Request, Response},
    json::{self, Value},
    policy::access::IdentityVerifier,
};

pub(super) const PATH: &str = "/v1/tenants/me/kill-switch";

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let authorize = || {
        queue_runs::authorize_resource(
            identity,
            &services,
            "admin:manage_tenants",
            "tenant_administration",
        )
    };
    let (tenant, actor) = match authorize() {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    if request.target != PATH || !request.trailers.is_empty() || request.body.len() > 1024 {
        return failure(422, "invalid_kill_switch_request");
    }
    let enabled = match request.method.as_str() {
        "GET" if request.body.is_empty() => None,
        "GET" => return failure(422, "invalid_kill_switch_request"),
        "POST" => {
            let types: Vec<_> = request.header_values("content-type").collect();
            if types.len() != 1
                || !std::str::from_utf8(types[0]).is_ok_and(|s| {
                    s.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .eq_ignore_ascii_case("application/json")
                })
            {
                return failure(415, "unsupported_media_type");
            }
            match std::str::from_utf8(&request.body)
                .ok()
                .and_then(|s| json::parse(s).ok())
            {
                Some(Value::Object(body))
                    if body.len() == 1 && matches!(body.get("enabled"), Some(Value::Bool(_))) =>
                {
                    Some(body["enabled"] == Value::Bool(true))
                }
                _ => return failure(422, "invalid_kill_switch_request"),
            }
        }
        _ => {
            let mut response = failure(405, "method_not_allowed");
            response.headers.push(("Allow".into(), "GET, POST".into()));
            return response;
        }
    };
    match tenant_stop::control(services.database, &tenant, &actor, enabled, || {
        authorize().is_ok_and(|(scope, user)| scope == tenant && user == actor)
    }) {
        Ok(state) => no_store(Response::json(200, &Value::Object(state))),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::OutcomeUnknown) => failure(503, "kill_switch_outcome_unknown"),
        Err(_) => failure(503, "kill_switch_unavailable"),
    }
}
