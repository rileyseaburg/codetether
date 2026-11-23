//! Atomically reserve a pending workspace and queue worker validation.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_create_http::Services,
    execution_rest::{access_failure, failure, no_store},
};
use crate::{
    conversations::{
        access::{self, Workspace, WorkspaceResolver},
        resume_notify,
    },
    execution::store::Publisher,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};
struct Stored(Object);
impl IdentityVerifier for Stored {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
struct Inserted(Workspace);
impl WorkspaceResolver for Inserted {
    fn resolve(&self, id: &str) -> Result<Option<Workspace>, access::Error> {
        Ok((id == self.0.id).then(|| Workspace {
            id: self.0.id.clone(),
            tenant_id: self.0.tenant_id.clone(),
            path: self.0.path.clone(),
        }))
    }
}
pub fn handle<P: Publisher>(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_, P>,
    now: &Timestamp,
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
    for permission in ["codebases:write", "tasks:write"] {
        let input = match build_input(
            &user,
            permission,
            &Object::from([("tenant_id".into(), Value::String(tenant.clone()))]),
            services.roles,
        ) {
            Ok(i) => i,
            Err(_) => return failure(401, "invalid_identity"),
        };
        match services.opa.evaluate(Rule::Access, &input) {
            Ok(true) => (),
            Ok(false) => return failure(403, "forbidden"),
            Err(_) => return failure(503, "policy_unavailable"),
        }
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.body.len() > 256 * 1024 {
        return failure(413, "registration_too_large");
    }
    if request.target.contains('?') {
        return failure(422, "invalid_registration");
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
    let Some(Value::Object(body)) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    else {
        return failure(422, "invalid_registration");
    };
    for (k, v) in body.iter() {
        let valid = match k.as_str() {
            "name" => {
                matches!(v,Value::String(s) if !s.trim().is_empty() && s.len()<=255 && !s.chars().any(char::is_control))
            }
            "path" => {
                matches!(v,Value::String(s) if !s.trim().is_empty() && s.len()<=4096 && !s.chars().any(char::is_control))
            }
            "workspace_id" => {
                matches!(v,Value::String(s) if !s.is_empty() && s.len()<=512 && !s.chars().any(char::is_control))
            }
            "description" => matches!(v,Value::String(s) if !s.contains('\0')),
            "agent_config" => matches!(v, Value::Object(_)),
            "worker_id" => {
                v == &Value::Null
                    || matches!(v, Value::String(s) if !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
            }
            "runtime" => v == &Value::String("container".into()),
            _ => false,
        };
        if !valid {
            return failure(422, "invalid_registration");
        }
    }
    let string = |key: &str| match body.get(key) {
        Some(Value::String(s)) => Some(s.as_str()),
        _ => None,
    };
    let (Some(name), Some(path)) = (string("name"), string("path")) else {
        return failure(422, "name_and_path_required");
    };
    let workspace_id = match string("workspace_id") {
        Some(s) => s.to_owned(),
        None => match Uuid::generate() {
            Ok(id) => id.hyphenated(),
            Err(_) => return failure(503, "id_unavailable"),
        },
    };
    let task_id = match Uuid::generate() {
        Ok(id) => id.hyphenated(),
        Err(_) => return failure(503, "id_unavailable"),
    };
    let result = (|| {
        let mut connection = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let worker=one(&mut connection,"SELECT jsonb_build_object('id',worker_id) FROM workers WHERE tenant_id=$1 AND status='active' AND last_seen>=$2::timestamptz-interval '300 seconds' AND ($3::text IS NULL OR worker_id=$3) ORDER BY last_seen DESC,worker_id LIMIT 1 FOR SHARE",&[Some(tenant),Some(&now.isoformat()),string("worker_id")])?.ok_or(Error::Forbidden)?;
        let Some(Value::String(worker)) = worker.get("id") else {
            return Err(Error::Unavailable);
        };
        let config = body
            .get("agent_config")
            .cloned()
            .unwrap_or(Value::Object(Object::new()));
        let stored=one(&mut connection,"WITH saved AS (INSERT INTO workspaces(id,tenant_id,worker_id,name,path,description,agent_config,status,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7::jsonb,'pending_registration',$8::timestamptz,$8::timestamptz) ON CONFLICT(id) DO NOTHING RETURNING id,tenant_id,path) SELECT to_jsonb(saved) FROM saved",&[Some(&workspace_id),Some(tenant),Some(worker),Some(name),Some(path),Some(string("description").unwrap_or("")),Some(&json::encode(&config)),Some(&now.isoformat())])?.ok_or(Error::Conflict)?;
        let text = |key: &str| match stored.get(key) {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(Error::Unavailable),
        };
        let inserted = Inserted(Workspace {
            id: text("id")?,
            tenant_id: Some(text("tenant_id")?),
            path: Some(text("path")?),
        });
        let binding = access::authorize_workspace(
            &workspace_id,
            &Stored(user.clone()),
            &inserted,
            services.opa,
            services.roles,
        )
        .map_err(|e| match e {
            access::Error::Forbidden => Error::Forbidden,
            _ => Error::Unavailable,
        })?;
        let submission = Object::from([
            ("workspace_id".into(), Value::String(workspace_id.clone())),
            (
                "title".into(),
                Value::String(format!("Register workspace: {name}")),
            ),
            (
                "prompt".into(),
                Value::String(format!("Validate and register workspace at path: {path}")),
            ),
            (
                "agent_type".into(),
                Value::String("register_workspace".into()),
            ),
        ]);
        let (_, mut prepared) =
            super::execution_create_http::prepare(&submission, &user, services.routing)
                .map_err(|_| Error::Invalid)?;
        let Some(Value::Object(mut metadata)) = prepared.arguments.remove("metadata") else {
            return Err(Error::Invalid);
        };
        for (key, value) in [
            ("target_worker_id", Value::String(worker.clone())),
            ("name", Value::String(name.into())),
            ("path", Value::String(path.into())),
            (
                "description",
                Value::String(string("description").unwrap_or("").into()),
            ),
            ("agent_config", config),
            ("workspace_id", Value::String(workspace_id.clone())),
        ] {
            metadata.insert(key.into(), value);
        }
        prepared
            .arguments
            .insert("metadata".into(), Value::Object(metadata));
        let task = super::execution_create::create_in_transaction(
            &mut connection,
            &binding,
            &prepared,
            &task_id,
            now,
        )?;
        command(&mut connection, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok((binding, task))
    })();
    match result {
        Ok((binding, task)) => {
            let mut response = no_store(Response::json(
                202,
                &Value::Object(Object::from([
                    ("success".into(), Value::Bool(true)),
                    ("pending".into(), Value::Bool(true)),
                    ("workspace_id".into(), Value::String(workspace_id)),
                    ("task_id".into(), Value::String(task_id)),
                ])),
            ));
            if services.publisher.publish(&task).is_err() {
                response
                    .headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            let notified = super::conversations::Database::from_config(services.database)
                .ok()
                .and_then(|database| {
                    let profiles = |tenant: &str, slug: &str| database.worker_profile(tenant, slug);
                    let owns = |tenant: &str, worker: &str, workspace: &str| {
                        database
                            .worker_owns(tenant, worker, workspace)
                            .map_err(|_| ())
                    };
                    let notifier = resume_notify::Notifier {
                        registry: services.workers,
                        profiles: &profiles,
                        owns: &owns,
                    };
                    notifier.publish_task(&binding, &task).ok()
                });
            match notified {
                Some(workers) => response.headers.push((
                    "X-CodeTether-Workers-Notified".into(),
                    workers.len().to_string(),
                )),
                None => response
                    .headers
                    .push(("X-CodeTether-Notification-Errors".into(), "1".into())),
            }
            response
        }
        Err(Error::Conflict) => failure(409, "workspace_id_conflict"),
        Err(Error::Forbidden) => failure(403, "registration_not_authorized_or_no_worker"),
        Err(Error::Invalid) => failure(422, "invalid_registration"),
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "detail".into(),
                    Value::String("registration_outcome_unknown".into()),
                ),
                ("workspace_id".into(), Value::String(workspace_id)),
                ("task_id".into(), Value::String(task_id)),
            ])),
        )),
        Err(_) => failure(503, "registration_unavailable"),
    }
}
