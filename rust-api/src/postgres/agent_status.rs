//! Tenant-scoped control-plane status, without probing the API host's home directory.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const STATUS: &str = "/v1/agent/status";
pub const DATABASE: &str = "/v1/agent/database/status";
fn replacement(path: &str) -> Option<&'static str> {
    match path {
        "/v1/agent/database/sessions" => Some("/v1/agent/runtime/sessions"),
        "/v1/agent/database/workspaces" | "/v1/agent/database/workspaces/deduplicate" => {
            Some("/v1/agent/workspaces/list")
        }
        "/v1/agent/database/workers" => Some("/v1/agent/workers"),
        _ => None,
    }
}
pub fn recognizes(path: &str) -> bool {
    matches!(path, STATUS | DATABASE) || replacement(path).is_some()
}
fn authorize(identity: &impl IdentityVerifier, services: &Services<'_>) -> Result<String, Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty() && s.len()<=1024))
    else {
        return Err(Error::Forbidden);
    };
    let input = build_input(
        &user,
        "agent:read",
        &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
        services.roles,
    )
    .map_err(|_| Error::Forbidden)?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok(tenant.clone())
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let result = (|| -> Result<Response, Error> {
        let tenant = authorize(identity, &services)?;
        if let Some(target) = replacement(request.path()) {
            if authorize(identity, &services)? != tenant {
                return Err(Error::Forbidden);
            }
            return Ok(no_store(Response::json(410,&Value::Object(Object::from([
                ("error".into(),Value::String("database_inspection_route_retired".into())),
                ("replacement".into(),Value::String(target.into())),
                ("detail".into(),Value::String("Use the tenant-scoped API. Duplicate workspaces are grouped for listing; this route no longer deletes records.".into())),
            ])))));
        }
        if !matches!(request.path(), STATUS | DATABASE) {
            return Ok(failure(404, "not_found"));
        }
        if request.method != "GET" {
            return Ok(failure(405, "method_not_allowed"));
        }
        if request.target != request.path() || !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch(
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; SET LOCAL statement_timeout='15s'",
        )
        .map_err(|_| Error::Unavailable)?;
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(&tenant)],
        )?;
        let stats=one(&mut c,"SELECT jsonb_build_object('workers',(SELECT count(*) FROM workers WHERE tenant_id=$1),'workspaces',(SELECT count(*) FROM workspaces WHERE tenant_id=$1 AND status IS DISTINCT FROM 'pending_registration'),'tasks',(SELECT count(*) FROM tasks WHERE tenant_id=$1),'sessions',(SELECT count(*) FROM sessions s JOIN workspaces w ON w.id=s.workspace_id WHERE w.tenant_id=$1 AND w.status IS DISTINCT FROM 'pending_registration' AND (s.tenant_id=$1 OR s.tenant_id IS NULL)))",&[Some(&tenant)])?.ok_or(Error::Unavailable)?;
        let body = if request.path() == DATABASE {
            Object::from([
                ("available".into(), Value::Bool(true)),
                (
                    "message".into(),
                    Value::String("PostgreSQL connected".into()),
                ),
                ("stats".into(), Value::Object(stats)),
            ])
        } else {
            let projects = stats.get("workspaces").cloned().ok_or(Error::Unavailable)?;
            let sessions = stats.get("sessions").cloned().ok_or(Error::Unavailable)?;
            Object::from([
                ("available".into(), Value::Bool(true)),
                (
                    "message".into(),
                    Value::String("Agent registry available".into()),
                ),
                ("agent_binary".into(), Value::Null),
                ("auto_start".into(), Value::Bool(false)),
                ("registered_workspaces".into(), projects.clone()),
                (
                    "runtime".into(),
                    Value::Object(Object::from([
                        ("available".into(), Value::Bool(true)),
                        ("source".into(), Value::String("postgresql".into())),
                        ("storage_path".into(), Value::Null),
                        ("projects".into(), projects),
                        ("sessions".into(), sessions),
                    ])),
                ),
            ])
        };
        if authorize(identity, &services)? != tenant {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok(no_store(Response::json(200, &Value::Object(body))))
    })();
    match result {
        Ok(response) => response,
        Err(Error::Forbidden) => failure(403, "agent_status_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_agent_status_request"),
        Err(_) => failure(503, "agent_status_unavailable"),
    }
}
