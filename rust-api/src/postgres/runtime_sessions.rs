//! Legacy runtime discovery projected from registered, tenant-scoped sessions.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const ROOT: &str = "/v1/agent/runtime/";
pub fn recognizes(path: &str) -> bool {
    path.starts_with(ROOT)
}
const VISIBLE: &str = "FROM sessions s JOIN workspaces w ON w.id=s.workspace_id WHERE w.tenant_id=$1 AND (s.tenant_id=$1 OR s.tenant_id IS NULL) AND w.status IS DISTINCT FROM 'pending_registration'";
const FIELDS: &str = "jsonb_build_object('id',s.id,'project_id',COALESCE(s.project_id,s.workspace_id),'workspace_id',s.workspace_id,'directory',COALESCE(s.directory,w.path),'title',COALESCE(s.title,'Untitled Session'),'version',s.version,'created_at',extract(epoch from s.created_at)*1000,'updated_at',extract(epoch from s.updated_at)*1000,'summary',s.summary)";
fn tenant(identity: &impl IdentityVerifier, services: &Services<'_>) -> Result<String, Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let Some(Value::String(tenant)) = user
        .get("tenant_id")
        .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
    else {
        return Err(Error::Forbidden);
    };
    let input = build_input(
        &user,
        "sessions:read",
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
        let owner = tenant(identity, &services)?;
        if request.method != "GET" {
            return Ok(failure(405, "method_not_allowed"));
        }
        if !request.body.is_empty() || request.target.len() > 16384 {
            return Err(Error::Invalid);
        }
        let path = request.path().strip_prefix(ROOT).ok_or(Error::Invalid)?;
        let mut query = std::collections::BTreeMap::new();
        if let Some((_, raw)) = request.target.split_once('?') {
            for part in raw.split('&') {
                let (k, v) = part.split_once('=').ok_or(Error::Invalid)?;
                let v =
                    crate::conversations::session_listing_http::decode(v).ok_or(Error::Invalid)?;
                if query.insert(k, v).is_some() {
                    return Err(Error::Invalid);
                }
            }
        }
        let allowed: &[&str] = if path == "sessions" {
            &["project_id", "limit", "offset"]
        } else if path.ends_with("/messages") {
            &["limit", "offset"]
        } else if path.ends_with("/parts") {
            &["message_id", "limit"]
        } else {
            &[]
        };
        if query.keys().any(|k| !allowed.contains(k)) {
            return Err(Error::Invalid);
        }
        let number = |key, default| {
            query
                .get(key)
                .map(|v| v.parse::<u32>().map_err(|_| Error::Invalid))
                .unwrap_or(Ok(default))
        };
        let limit = number("limit", 50)?;
        let offset = number("offset", 0)?;
        if !(1..=500).contains(&limit) || offset > 1_000_000 {
            return Err(Error::Invalid);
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; SET LOCAL statement_timeout='15s'; SET LOCAL TIME ZONE 'UTC'").map_err(|_|Error::Unavailable)?;
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(&owner)],
        )?;
        rows(
            &mut c,
            "SELECT jsonb_build_object('id',id) FROM workspaces WHERE tenant_id=$1 ORDER BY id FOR SHARE",
            &[Some(&owner)],
        )?;
        rows(
            &mut c,
            &format!("SELECT jsonb_build_object('id',s.id) {VISIBLE} ORDER BY s.id FOR SHARE OF s"),
            &[Some(&owner)],
        )?;
        let mut status = 200;
        let row=match path{
            "status"=>one(&mut c,&format!("SELECT jsonb_build_object('available',true,'message','Registered agent runtime sessions','source','postgresql','storage_path',NULL,'projects',(SELECT count(*) FROM workspaces WHERE tenant_id=$1 AND status IS DISTINCT FROM 'pending_registration'),'sessions',(SELECT count(*) {VISIBLE}))"),&[Some(&owner)])?,
            "projects"=>one(&mut c,"SELECT jsonb_build_object('projects',COALESCE(jsonb_agg(jsonb_build_object('id',w.id,'worktree',w.path,'vcs',CASE WHEN w.git_url IS NOT NULL THEN 'git' ELSE NULL END,'vcs_dir',NULL,'created_at',extract(epoch from w.created_at)*1000,'updated_at',extract(epoch from w.updated_at)*1000,'session_count',(SELECT count(*) FROM sessions s WHERE s.workspace_id=w.id AND (s.tenant_id=w.tenant_id OR s.tenant_id IS NULL))) ORDER BY w.updated_at DESC,w.id),'[]'::jsonb)) FROM workspaces w WHERE tenant_id=$1 AND status IS DISTINCT FROM 'pending_registration'",&[Some(&owner)])?,
            "sessions"=>{
                let project=query.get("project_id").map(String::as_str);
                one(&mut c,&format!("WITH visible AS (SELECT s.*,w.path {VISIBLE} AND ($2::text IS NULL OR s.project_id=$2 OR s.workspace_id=$2)), page AS (SELECT * FROM visible ORDER BY updated_at DESC,id LIMIT $3::int OFFSET $4::int) SELECT jsonb_build_object('sessions',COALESCE((SELECT jsonb_agg({FIELDS} ORDER BY s.updated_at DESC,s.id) FROM page s JOIN workspaces w ON w.id=s.workspace_id),'[]'::jsonb),'total',(SELECT count(*) FROM visible),'limit',$3::int,'offset',$4::int)"),&[Some(&owner),project,Some(&limit.to_string()),Some(&offset.to_string())])?
            }
            _=>{
                let rest=path.strip_prefix("sessions/").ok_or(Error::Invalid)?;
                let (id,kind)=rest.split_once('/').unwrap_or((rest,""));
                let id=crate::conversations::worker_sync_http::segment(id).ok_or(Error::Invalid)?;
                if !matches!(kind,""|"messages"|"parts"){return Err(Error::Invalid);}
                let Some(session)=one(&mut c,&format!("SELECT {FIELDS} {VISIBLE} AND s.id=$2"),&[Some(&owner),Some(&id)])?else{return Ok(failure(404,"session_not_found"))};
                if kind=="parts"{
                    status=410;
                    Some(Object::from([("error".into(),Value::String("filesystem_parts_retired".into())),("detail".into(),Value::String("Read stored content and tool_calls from this runtime session's messages endpoint.".into()))]))
                }else if kind.is_empty(){Some(Object::from([("session".into(),Value::Object(session))]))}else{
                    one(&mut c,"WITH page AS (SELECT * FROM session_messages WHERE session_id=$1 ORDER BY created_at,id LIMIT $2::int OFFSET $3::int) SELECT jsonb_build_object('messages',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',id,'session_id',session_id,'role',role,'created_at',extract(epoch from created_at)*1000,'model',model,'cost',cost,'tokens',CASE WHEN tokens::text ~ '^[0-9]{1,9}$' THEN (tokens::text)::bigint WHEN (tokens->>'total') ~ '^[0-9]{1,9}$' THEN (tokens->>'total')::bigint ELSE NULL END,'content',content,'tool_calls',tool_calls) ORDER BY created_at,id) FROM page),'[]'::jsonb),'total',(SELECT count(*) FROM session_messages WHERE session_id=$1),'session_id',$1::text,'limit',$2::int,'offset',$3::int)",&[Some(&id),Some(&limit.to_string()),Some(&offset.to_string())])?
                }
            }
        }.ok_or(Error::Unavailable)?;
        if tenant(identity, &services)? != owner {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok(no_store(Response::json(status, &Value::Object(row))))
    })();
    match result {
        Ok(response) => response,
        Err(Error::Invalid) => failure(422, "invalid_runtime_request"),
        Err(Error::Forbidden) => failure(403, "runtime_forbidden"),
        Err(_) => failure(503, "runtime_unavailable"),
    }
}
