//! Durable user workspace associations; labels never confer workspace authority.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub fn route(path: &str) -> Option<(String, Option<String>)> {
    let mut parts = path.strip_prefix("/v1/auth/user/")?.split('/');
    let user = decode(parts.next()?)?;
    if !matches!(parts.next()?, "workspaces" | "codebases") {
        return None;
    }
    let workspace = match parts.next() {
        Some(part) => Some(decode(part)?),
        None => None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((user, workspace))
}
fn decode(s: &str) -> Option<String> {
    let s = crate::conversations::session_listing_http::decode(s)?;
    if s.is_empty() || s.len() > 512 || s.contains('/') || s.chars().any(char::is_control) {
        None
    } else {
        Some(s)
    }
}
fn subject(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    owner: &str,
) -> Result<String, Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(&user, "codebases:read", &Object::new(), services.roles)
        .map_err(|_| Error::Forbidden)?;
    let Some(Value::Object(who)) = input.get("user") else {
        return Err(Error::Forbidden);
    };
    if text(who, "user_id")? != Some(owner) {
        return Err(Error::Forbidden);
    }
    let tenant = text(who, "tenant_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let resource = Object::from([
        ("type".into(), Value::String("user_workspaces".into())),
        ("owner_id".into(), Value::String(owner.into())),
        ("tenant_id".into(), Value::String(tenant.into())),
    ]);
    let input = build_input(&user, "codebases:read", &resource, services.roles)
        .map_err(|_| Error::Forbidden)?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok(tenant.into())
}
const PROJECTION: &str = "jsonb_build_object('user_id',a.user_id,'workspace_id',w.id,'codebase_id',w.id,'workspace_name',w.name,'codebase_name',w.name,'workspace_path',w.path,'codebase_path',w.path,'role',a.role,'created_at',a.created_at,'last_accessed',a.last_accessed)";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    let result = (|| {
        let (owner, item) = route(request.path()).ok_or(Error::Invalid)?;
        let tenant = subject(identity, &services, &owner)?;
        if request.target != request.path() {
            return Err(Error::Invalid);
        }
        let valid = matches!(
            (request.method.as_str(), item.as_ref()),
            ("GET" | "POST", None) | ("DELETE", Some(_))
        );
        if !valid {
            let mut r = failure(405, "method_not_allowed");
            r.headers.push((
                "Allow".into(),
                if item.is_some() {
                    "DELETE"
                } else {
                    "GET, POST"
                }
                .into(),
            ));
            return Ok(r);
        }
        let mut workspace = item;
        let mut role = String::new();
        if request.method == "POST" {
            let types = request.header_values("content-type").collect::<Vec<_>>();
            if types.len() != 1
                || !std::str::from_utf8(types[0]).is_ok_and(|s| {
                    s.split(';')
                        .next()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
                })
                || request.body.len() > 16384
            {
                return Err(Error::Invalid);
            }
            let Value::Object(body) =
                json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                    .map_err(|_| Error::Invalid)?
            else {
                return Err(Error::Invalid);
            };
            if body
                .keys()
                .any(|k| !matches!(k.as_str(), "workspace_id" | "codebase_id" | "role"))
            {
                return Err(Error::Invalid);
            }
            let modern = text(&body, "workspace_id")?;
            let legacy = text(&body, "codebase_id")?;
            if modern.is_some() && legacy.is_some() && modern != legacy {
                return Err(Error::Invalid);
            }
            workspace = Some(
                modern
                    .or(legacy)
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 512
                            && !s.contains('/')
                            && !s.chars().any(char::is_control)
                    })
                    .ok_or(Error::Invalid)?
                    .into(),
            );
            role = text(&body, "role")?.unwrap_or("owner").into();
            if !matches!(role.as_str(), "owner" | "collaborator" | "viewer") {
                return Err(Error::Invalid);
            }
        } else if !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'")
            .map_err(|_| Error::Unavailable)?;
        if one(&mut c,"SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 AND status='active' FOR SHARE",&[Some(&owner),Some(&tenant)])?.is_none(){return Ok(failure(404,"user_not_found"));}
        if let Some(workspace) = &workspace
            && one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND status IS DISTINCT FROM 'pending_registration' FOR SHARE",&[Some(workspace),Some(&tenant)])?.is_none(){return Ok(failure(404,"workspace_not_found"));}
        let result=match request.method.as_str(){
            "GET"=>Value::Array(rows(&mut c,&format!("SELECT {PROJECTION} FROM user_workspace_associations a JOIN workspaces w ON w.id=a.workspace_id AND w.tenant_id=a.tenant_id WHERE a.user_id=$1 AND a.tenant_id=$2 AND w.status IS DISTINCT FROM 'pending_registration' ORDER BY a.created_at,w.id FOR SHARE OF a,w"),&[Some(&owner),Some(&tenant)])?.into_iter().map(Value::Object).collect()),
            "POST"=>{
                one(&mut c,"WITH saved AS (INSERT INTO user_workspace_associations(tenant_id,user_id,workspace_id,role) VALUES($1,$2,$3,$4) ON CONFLICT(tenant_id,user_id,workspace_id) DO UPDATE SET last_accessed=clock_timestamp() RETURNING workspace_id) SELECT to_jsonb(saved) FROM saved",&[Some(&tenant),Some(&owner),workspace.as_deref(),Some(&role)])?.ok_or(Error::Unavailable)?;
                let row=one(&mut c,&format!("SELECT {PROJECTION} FROM user_workspace_associations a JOIN workspaces w ON w.id=a.workspace_id WHERE a.user_id=$1 AND a.tenant_id=$2 AND a.workspace_id=$3"),&[Some(&owner),Some(&tenant),workspace.as_deref()])?.ok_or(Error::Unavailable)?;
                Value::Object(Object::from([("success".into(),Value::Bool(true)),("association".into(),Value::Object(row))]))
            },
            _=>{let removed=one(&mut c,"WITH removed AS (DELETE FROM user_workspace_associations WHERE user_id=$1 AND tenant_id=$2 AND workspace_id=$3 RETURNING workspace_id) SELECT to_jsonb(removed) FROM removed",&[Some(&owner),Some(&tenant),workspace.as_deref()])?.is_some();Value::Object(Object::from([("success".into(),Value::Bool(removed))]))}
        };
        if subject(identity, &services, &owner)? != tenant {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(no_store(Response::json(200, &result)))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Invalid) => failure(422, "invalid_workspace_association"),
        Err(Error::Forbidden) => failure(403, "workspace_association_forbidden"),
        Err(_) => failure(503, "workspace_association_unavailable"),
    }
}
