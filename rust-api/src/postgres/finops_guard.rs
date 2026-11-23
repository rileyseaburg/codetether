//! Pre-operation budget checks; dependency failures never grant admission.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    usage,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/finops/budget-check";
pub fn requires_check(request: &Request) -> bool {
    if !matches!(request.method.as_str(), "POST" | "PUT") {
        return false;
    }
    let p = request.path().trim_end_matches('/');
    matches!(
        p,
        "/v1/agent/tasks" | "/v1/automation/tasks" | "/v1/agent/send-message"
    ) || crate::conversations::resume_request::route(p).is_some()
        || (p.starts_with("/v1/agent/codebases/")
            && p.contains("/sessions/")
            && p.ends_with("/messages"))
}
pub fn check(database: &usage::Config, tenant: &str, now: &Timestamp) -> Result<Object, Error> {
    let mut conn = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    configure(&mut conn)?;
    one(
        &mut conn,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )?
    .ok_or(Error::Unavailable)?;
    let result = one(
        &mut conn,
        include_str!("../../sql/finops_guard.sql"),
        &[Some(tenant), Some(&now.isoformat())],
    )?
    .ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle)?;
    Ok(result)
}
fn configure(conn: &mut Session) -> Result<(), Error> {
    let result = conn
        .query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    if result.command != "SET" || result.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    Ok(())
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    database: &usage::Config,
    now: &Timestamp,
) -> Option<Response> {
    let public_check = request.path() == PATH;
    if public_check && request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return Some(r);
    }
    if public_check && (request.target.contains('?') || !request.body.is_empty()) {
        return Some(failure(422, "invalid_budget_check"));
    }
    let user = match identity.verify() {
        Ok(v) => v,
        Err(_) => return Some(failure(401, "unauthenticated")),
    };
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return Some(failure(403, "tenant_required"));
    };
    let result = match check(database, tenant, now) {
        Ok(v) => v,
        Err(_) => return Some(failure(503, "budget_check_unavailable")),
    };
    if public_check {
        return Some(no_store(Response::json(200, &Value::Object(result))));
    }
    match result.get("allowed") {
        Some(Value::Bool(true)) => None,
        Some(Value::Bool(false)) => {
            let payload = Value::Object(Object::from([
                (
                    "detail".into(),
                    result.get("reason").cloned().unwrap_or(Value::Null),
                ),
                ("error_code".into(), Value::String("BUDGET_EXCEEDED".into())),
                (
                    "upgrade_url".into(),
                    Value::String("/dashboard/billing".into()),
                ),
            ]));
            Some(no_store(Response::json(402, &payload)))
        }
        _ => Some(failure(503, "budget_check_unavailable")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_work_starting_routes_require_admission() {
        let mut request = Request {
            method: "POST".into(),
            target: "/v1/agent/tasks".into(),
            headers: vec![],
            trailers: vec![],
            body: vec![],
        };
        for path in [
            "/v1/agent/tasks",
            "/v1/automation/tasks/",
            "/v1/agent/send-message",
            "/v1/agent/codebases/w/sessions/s/messages",
            "/v1/agent/workspaces/w/sessions/s/resume",
        ] {
            request.target = path.into();
            assert!(requires_check(&request), "{path}");
        }
        for path in ["/mcp", "/v1/finops/forecast", "/v1/agent/tasks/id/cancel"] {
            request.target = path.into();
            assert!(!requires_check(&request));
        }
        request.target = "/v1/agent/tasks".into();
        request.method = "GET".into();
        assert!(!requires_check(&request));
    }
}
