//! Persistent user session tracking, separate from worker execution sessions.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};

pub fn route(path: &str) -> Option<(Option<String>, Option<String>)> {
    if let Some(id) = path.strip_prefix("/v1/auth/agent-sessions/") {
        return Some((None, Some(segment(id)?)));
    }
    let mut p = path.strip_prefix("/v1/auth/user/")?.split('/');
    let owner = segment(p.next()?)?;
    if p.next()? != "agent-sessions" {
        return None;
    }
    let item = match p.next() {
        Some(id) => Some(segment(id)?),
        None => None,
    };
    if p.next().is_some() {
        return None;
    }
    Some((Some(owner), item))
}
fn segment(raw: &str) -> Option<String> {
    let value = crate::conversations::session_listing_http::decode(raw)?;
    if value.is_empty()
        || value.len() > 512
        || value.contains('/')
        || value.chars().any(char::is_control)
    {
        None
    } else {
        Some(value)
    }
}
fn subject(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    permission: &str,
    owner: Option<&str>,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(&user, permission, &Object::new(), services.roles)
        .map_err(|_| Error::Forbidden)?;
    let Some(Value::Object(who)) = input.get("user") else {
        return Err(Error::Forbidden);
    };
    let id = text(who, "user_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let tenant = text(who, "tenant_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    if owner.is_some_and(|owner| owner != id) {
        return Err(Error::Forbidden);
    }
    let resource = Object::from([
        ("type".into(), Value::String("user_agent_sessions".into())),
        ("owner_id".into(), Value::String(id.into())),
        ("tenant_id".into(), Value::String(tenant.into())),
    ]);
    let input =
        build_input(&user, permission, &resource, services.roles).map_err(|_| Error::Forbidden)?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok((id.into(), tenant.into()))
}
const PROJECTION: &str = "jsonb_build_object('user_id',s.user_id,'session_id',s.session_id,'workspace_id',s.workspace_id,'codebase_id',s.workspace_id,'agent_type',s.agent_type,'agent_session_id',NULL,'created_at',s.created_at,'last_activity',s.last_activity,'device_id',s.device_id,'message_count',0)";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let result = (|| {
        let (owner, item) = route(request.path()).ok_or(Error::Invalid)?;
        let permission = match (request.method.as_str(), item.is_some()) {
            ("GET", _) => "sessions:read",
            ("POST", false) => "sessions:write",
            ("DELETE", true) => "sessions:delete",
            _ => return Ok(failure(405, "method_not_allowed")),
        };
        let (user, tenant) = subject(identity, &services, permission, owner.as_deref())?;
        if !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let mut parameters = Object::new();
        if let Some((_, query)) = request.target.split_once('?') {
            if request.method != "POST" {
                return Err(Error::Invalid);
            }
            for pair in query.split('&') {
                let (key, value) = pair.split_once('=').ok_or(Error::Invalid)?;
                let key = crate::conversations::session_listing_http::decode(key)
                    .ok_or(Error::Invalid)?;
                let value = crate::conversations::session_listing_http::decode(value)
                    .ok_or(Error::Invalid)?;
                if !matches!(
                    key.as_str(),
                    "workspace_id" | "codebase_id" | "agent_type" | "device_id"
                ) || parameters.contains_key(&key)
                    || value.is_empty()
                    || value.len() > 512
                    || value.chars().any(char::is_control)
                {
                    return Err(Error::Invalid);
                }
                parameters.insert(key, Value::String(value));
            }
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?;
        if one(&mut c,"SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 AND status='active' FOR SHARE",&[Some(&user),Some(&tenant)])?.is_none(){return Ok(failure(404,"user_not_found"))}
        let result = if request.method == "POST" {
            let modern = text(&parameters, "workspace_id")?;
            let legacy = text(&parameters, "codebase_id")?;
            if modern.is_some() && legacy.is_some() && modern != legacy {
                return Err(Error::Invalid);
            }
            let workspace = modern
                .or(legacy)
                .filter(|s| !s.contains('/'))
                .ok_or(Error::Invalid)?;
            if one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND status IS DISTINCT FROM 'pending_registration' FOR SHARE",&[Some(workspace),Some(&tenant)])?.is_none(){return Ok(failure(404,"workspace_not_found"))}
            let row=one(&mut c,&format!("WITH s AS (INSERT INTO user_agent_sessions(user_id,tenant_id,workspace_id,agent_type,device_id) VALUES($1,$2,$3,$4,$5) RETURNING *) SELECT {PROJECTION} FROM s"),&[Some(&user),Some(&tenant),Some(workspace),Some(text(&parameters,"agent_type")?.unwrap_or("build")),text(&parameters,"device_id")?])?.ok_or(Error::Unavailable)?;
            Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("session".into(), Value::Object(row)),
            ]))
        } else {
            let sql = format!(
                "SELECT {PROJECTION} FROM user_agent_sessions s JOIN workspaces w ON w.id=s.workspace_id AND w.tenant_id=s.tenant_id WHERE s.user_id=$1 AND s.tenant_id=$2 AND ($3::text IS NULL OR s.session_id=$3) AND w.status IS DISTINCT FROM 'pending_registration' ORDER BY s.created_at,s.session_id FOR UPDATE OF s FOR SHARE OF w"
            );
            let mut found = rows(&mut c, &sql, &[Some(&user), Some(&tenant), item.as_deref()])?;
            if item.is_some() && found.is_empty() {
                return Ok(failure(404, "session_not_found"));
            }
            if request.method == "DELETE" {
                one(&mut c,"WITH removed AS (DELETE FROM user_agent_sessions WHERE session_id=$1 AND user_id=$2 AND tenant_id=$3 RETURNING session_id) SELECT to_jsonb(removed) FROM removed",&[item.as_deref(),Some(&user),Some(&tenant)])?.ok_or(Error::Unavailable)?;
                Value::Object(Object::from([
                    ("success".into(), Value::Bool(true)),
                    ("message".into(), Value::String("Session closed".into())),
                ]))
            } else if item.is_some() {
                Value::Object(found.remove(0))
            } else {
                Value::Array(found.into_iter().map(Value::Object).collect())
            }
        };
        if subject(identity, &services, permission, owner.as_deref())? != (user, tenant) {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(no_store(Response::json(200, &result)))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_agent_session"),
        Err(Error::Forbidden) => failure(403, "agent_session_forbidden"),
        Err(_) => failure(503, "agent_session_unavailable"),
    }
}
