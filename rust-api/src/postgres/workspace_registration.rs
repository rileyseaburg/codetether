//! Worker-confirmed workspace registration. Remote paths are never opened locally.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    usage::Config,
};
use crate::{
    conversations::worker_sync::{self, IdentityVerifier},
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    timestamp::Timestamp,
};

pub const PATH: &str = "/v1/agent/workspaces";
fn string<'a>(body: &'a Object, key: &str) -> Option<&'a str> {
    match body.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    config: &Config,
    now: &Timestamp,
) -> Response {
    let worker = match identity.verify_worker() {
        Ok(w) if !w.id.is_empty() && !w.tenant.is_empty() => w,
        Ok(_) => return failure(401, "invalid_worker_identity"),
        Err(e) => {
            return failure(
                match e {
                    worker_sync::Error::Unauthenticated => 401,
                    worker_sync::Error::Forbidden => 403,
                    _ => 503,
                },
                "worker_identity_unavailable",
            );
        }
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target.contains('?') {
        return failure(422, "invalid_workspace_request");
    }
    if request.body.len() > 256 * 1024 {
        return failure(413, "workspace_registration_too_large");
    }
    let types: Vec<_> = request.header_values("content-type").collect();
    if types.len() != 1
        || !std::str::from_utf8(types[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return failure(415, "unsupported_media_type");
    }
    let body = match std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    {
        Some(Value::Object(body)) => body,
        _ => return failure(422, "invalid_workspace_registration"),
    };
    for (key, value) in body.iter() {
        let valid = match key.as_str() {
            "name" => {
                matches!(value,Value::String(s) if !s.trim().is_empty() && s.len()<=255 && !s.chars().any(char::is_control))
            }
            "path" => {
                matches!(value,Value::String(s) if !s.is_empty() && s.len()<=4096 && !s.chars().any(char::is_control))
            }
            "workspace_id" | "worker_id" => {
                matches!(value,Value::String(s) if !s.is_empty() && s.len()<=512 && !s.chars().any(char::is_control))
            }
            "description" => matches!(value,Value::String(s) if !s.contains('\0')),
            "agent_config" => matches!(value, Value::Object(_)),
            "git_url" | "git_branch" => {
                *value == Value::Null
                    || matches!(value,Value::String(s) if s.len()<=4096 && !s.chars().any(char::is_control))
            }
            "runtime" => value == &Value::String("container".into()),
            _ => false,
        };
        if !valid {
            return failure(422, "invalid_workspace_registration");
        }
    }
    let (Some(name), Some(path), Some(claimed)) = (
        string(&body, "name"),
        string(&body, "path"),
        string(&body, "worker_id"),
    ) else {
        return failure(422, "worker_confirmed_registration_required");
    };
    if claimed != worker.id {
        return failure(403, "worker_mismatch");
    }
    let id = match string(&body, "workspace_id") {
        Some(s) => s.to_owned(),
        None => match Uuid::generate() {
            Ok(id) => id.hyphenated(),
            Err(_) => return failure(503, "id_unavailable"),
        },
    };
    let description = string(&body, "description").unwrap_or("");
    let agent_config = json::encode(
        body.get("agent_config")
            .unwrap_or(&Value::Object(Object::new())),
    );
    let result = (|| {
        let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        if one(&mut connection,"SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 FOR UPDATE",&[Some(&worker.id),Some(&worker.tenant)])?.is_none(){return Err(Error::Forbidden);}
        // A caller-selected ID may only update this worker's existing binding
        // at the same remote path. It cannot reassign existing session/task data.
        let row=one(&mut connection,
            "WITH saved AS (
                INSERT INTO workspaces(id,tenant_id,worker_id,name,path,description,agent_config,git_url,git_branch,status,created_at,updated_at)
                VALUES ($1,$2,$3,$4,$5,$6,$7::jsonb,$8,COALESCE($9,'main'),'active',$10::timestamptz,$10::timestamptz)
                ON CONFLICT(id) DO UPDATE SET status='active',name=EXCLUDED.name,description=EXCLUDED.description,agent_config=EXCLUDED.agent_config,
                    git_url=COALESCE(EXCLUDED.git_url,workspaces.git_url),git_branch=COALESCE($9,workspaces.git_branch),updated_at=EXCLUDED.updated_at
                WHERE workspaces.tenant_id=EXCLUDED.tenant_id AND workspaces.worker_id=EXCLUDED.worker_id AND workspaces.path=EXCLUDED.path
                RETURNING *
             ) SELECT CASE WHEN octet_length(to_jsonb(saved)::text)>1000000 THEN jsonb_build_object('__oversized',true) ELSE to_jsonb(saved) END FROM saved",
            &[Some(&id),Some(&worker.tenant),Some(&worker.id),Some(name),Some(path),Some(description),Some(&agent_config),string(&body,"git_url"),string(&body,"git_branch"),Some(&now.isoformat())])?.ok_or(Error::Conflict)?;
        if row.get("__oversized") == Some(&Value::Bool(true)) {
            return Err(Error::Invalid);
        }
        one(&mut connection,
            "WITH saved AS (UPDATE workers SET advertised_workspaces=CASE WHEN COALESCE(advertised_workspaces,'[]'::jsonb) ? $3 THEN advertised_workspaces ELSE COALESCE(advertised_workspaces,'[]'::jsonb)||jsonb_build_array($3::text) END WHERE worker_id=$1 AND tenant_id=$2 RETURNING worker_id) SELECT to_jsonb(saved) FROM saved",
            &[Some(&worker.id),Some(&worker.tenant),Some(&id)])?.ok_or(Error::Unavailable)?;
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(Value::Object(Object::from([
            ("success".into(), Value::Bool(true)),
            ("workspace".into(), Value::Object(row)),
        ])))
    })();
    match result {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(Error::Forbidden) => failure(403, "worker_not_registered"),
        Err(Error::Conflict) => failure(409, "workspace_binding_conflict"),
        Err(Error::Invalid) => failure(413, "workspace_response_too_large"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("workspace_registration_outcome_unknown".into()),
                ),
                ("workspace_id".into(), Value::String(id)),
            ])),
        )),
        Err(_) => failure(503, "workspace_registration_unavailable"),
    }
}
