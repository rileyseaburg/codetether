//! Atomic PRD conversation/message/task admission.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    conversations::Database,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    prd_input, queue_runs,
};
use crate::{
    conversations::{access, resume_notify},
    execution::AgentTask,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/ralph/chat";
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    let scope = || {
        let a = queue_runs::authorize(identity, &services, "ralph:write")?;
        if queue_runs::authorize(identity, &services, "tasks:write")? != a {
            return Err(failure(403, "forbidden"));
        }
        Ok(a)
    };
    let initial = match scope() {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let input = match prd_input::parse(request) {
        Ok(v) => v,
        Err(s) => return failure(s, "invalid_prd_chat"),
    };
    let uuid = || {
        Uuid::generate()
            .map(|v| v.hyphenated())
            .map_err(|_| Error::Unavailable)
    };
    let task_id = match uuid() {
        Ok(v) => v,
        Err(_) => return failure(503, "identifier_unavailable"),
    };
    let result = (|| {
        let db = Database::from_config(&runtime.database).map_err(|_| Error::Unavailable)?;
        let binding = input
            .workspace
            .as_ref()
            .map(|w| {
                access::authorize_workspace(w, identity, &db, &runtime.opa, &runtime.roles).map_err(
                    |e| match e {
                        access::Error::Unavailable => Error::Unavailable,
                        _ => Error::Forbidden,
                    },
                )
            })
            .transpose()?;
        if binding.as_ref().is_some_and(|w| w.tenant_id() != initial.0) {
            return Err(Error::Forbidden);
        }
        let mut c = runtime.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        one(
            &mut c,
            "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
            &[Some(&initial.0)],
        )?
        .ok_or(Error::Forbidden)?;
        let budget = one(
            &mut c,
            include_str!("../../sql/finops_guard.sql"),
            &[Some(&initial.0), Some(&now.isoformat())],
        )?
        .ok_or(Error::Unavailable)?;
        if budget.get("allowed") != Some(&Value::Bool(true)) {
            return Err(Error::Forbidden);
        }
        if let Some(worker) = &input.worker {
            one(&mut c,"SELECT jsonb_build_object('id',worker_id) FROM workers WHERE worker_id=$1 AND tenant_id=$2 FOR SHARE",&[Some(worker),Some(&initial.0)])?.ok_or(Error::Forbidden)?;
        }
        let mut metadata = Object::from([
            ("prd_chat".into(), Value::Bool(true)),
            (
                "conversation_id".into(),
                Value::String(input.conversation.clone()),
            ),
            ("tenant_id".into(), Value::String(initial.0.clone())),
            ("user_id".into(), Value::String(initial.1.clone())),
        ]);
        if let Some(worker) = &input.worker {
            metadata.insert("target_worker_id".into(), Value::String(worker.clone()));
        }
        let date = now.isoformat();
        if let Some(w) = &binding {
            one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR UPDATE",&[Some(w.id()),Some(&initial.0),Some(w.path())])?.ok_or(Error::Forbidden)?;
            super::knative_cleanup::check_new_work(&mut c, &initial.0, w.id())?;
            let existing = one(
                &mut c,
                "SELECT jsonb_build_object('session_id',session_id) FROM prd_chat_sessions WHERE workspace_id=$1 AND conversation_id=$2 FOR UPDATE",
                &[Some(w.id()), Some(&input.conversation)],
            )?;
            let session = if let Some(row) = existing {
                let id = text(&row, "session_id")?.ok_or(Error::Invalid)?.to_owned();
                one(&mut c,"SELECT jsonb_build_object('id',id) FROM sessions WHERE id=$1 AND workspace_id=$2 AND (tenant_id=$3 OR tenant_id IS NULL) FOR UPDATE",&[Some(&id),Some(w.id()),Some(&initial.0)])?.ok_or(Error::Forbidden)?;
                id
            } else {
                let id = uuid()?;
                c.query("INSERT INTO sessions(id,workspace_id,tenant_id,title,created_at,updated_at) VALUES($1,$2,$3,$4,$5::timestamptz,$5::timestamptz)",&[Some(&id),Some(w.id()),Some(&initial.0),Some(&input.title),Some(&date)]).map_err(|_|Error::Unavailable)?;
                c.query("INSERT INTO prd_chat_sessions(workspace_id,session_id,title,conversation_id,created_at,updated_at) VALUES($1,$2,$3,$4,$5::timestamptz,$5::timestamptz)",&[Some(w.id()),Some(&id),Some(&input.title),Some(&input.conversation),Some(&date)]).map_err(|_|Error::Unavailable)?;
                id
            };
            c.query("INSERT INTO session_messages(id,session_id,role,content,created_at) VALUES($1,$2,'user',$3,$4::timestamptz)",&[Some(&uuid()?),Some(&session),Some(&input.message),Some(&date)]).map_err(|_|Error::Unavailable)?;
            c.query("UPDATE prd_chat_sessions SET title=$3,updated_at=$4::timestamptz WHERE workspace_id=$1 AND session_id=$2",&[Some(w.id()),Some(&session),Some(&input.title),Some(&date)]).map_err(|_|Error::Unavailable)?;
            c.query(
                "UPDATE sessions SET updated_at=$2::timestamptz WHERE id=$1",
                &[Some(&session), Some(&date)],
            )
            .map_err(|_| Error::Unavailable)?;
            metadata.insert("session_id".into(), Value::String(session));
        }
        let (_, metadata) = runtime
            .routing
            .select(crate::routing::Request {
                prompt: &input.prompt,
                agent_type: "general",
                file_count: 0,
                metadata: &metadata,
                model: input.model.as_deref(),
                model_ref: None,
                target_agent: None,
                personality: None,
            })
            .map_err(|_| Error::Invalid)?;
        let model = text(&metadata, "model")?;
        let encoded = json::encode(&Value::Object(metadata.clone()));
        let row=one(&mut c,"WITH created AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,metadata,model,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'general',5,$6::jsonb,$7,'pending',$8::timestamptz,$8::timestamptz) RETURNING *) SELECT to_jsonb(created) FROM created",&[Some(&task_id),Some(&initial.0),input.workspace.as_deref(),Some(&input.title),Some(&input.prompt),Some(&encoded),model,Some(&date)])?.ok_or(Error::Unavailable)?;
        let task = AgentTask::from_row(&row, now).map_err(|_| Error::Invalid)?;
        if scope().map_err(|_| Error::Forbidden)? != initial {
            return Err(Error::Forbidden);
        }
        if let Some(w) = &binding {
            let current =
                access::authorize_workspace(w.id(), identity, &db, &runtime.opa, &runtime.roles)
                    .map_err(|_| Error::Forbidden)?;
            if current.tenant_id() != w.tenant_id() || current.path() != w.path() {
                return Err(Error::Forbidden);
            }
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        drop(c);
        let notification = if let Some(w) = &binding {
            let profiles = |tenant: &str, slug: &str| db.worker_profile(tenant, slug);
            let owns = |tenant: &str, worker: &str, workspace: &str| {
                db.worker_owns(tenant, worker, workspace).map_err(|_| ())
            };
            resume_notify::Notifier {
                registry: &runtime.workers,
                profiles: &profiles,
                owns: &owns,
            }
            .publish_task(w, &task)
            .map(|_| ())
            .map_err(|_| Error::Unavailable)
        } else {
            super::dispatch_create::notify(runtime, &initial.0, &task)
        };
        let published = runtime.execution_publisher.publish(&task);
        Ok(notification.is_err() || published.is_err())
    })();
    match result {
        Ok(failed) => {
            let mut r = no_store(Response::json(
                200,
                &Value::Object(Object::from([
                    ("task_id".into(), Value::String(task_id)),
                    ("status".into(), Value::String("pending".into())),
                ])),
            ));
            if failed {
                r.headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            r
        }
        Err(Error::OutcomeUnknown) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                ("error".into(), Value::String("chat_commit_unknown".into())),
                ("task_id".into(), Value::String(task_id)),
            ])),
        )),
        Err(Error::Forbidden) => failure(403, "chat_admission_denied"),
        Err(_) => failure(503, "chat_unavailable"),
    }
}
