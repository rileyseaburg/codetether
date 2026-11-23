//! Durable workspace trigger admission for persistent workers.
use super::{
    agent_trigger_admit::{self, Admission},
    agent_trigger_input::Input,
    agent_trigger_operation::Scope,
    conversation_runtime::Runtime,
    conversations::Database,
    execution_claim::{Error, text},
    execution_rest::{failure, no_store},
};
use crate::{
    conversations::{access, resume_notify},
    execution::AgentTask,
    http::{Request, Response},
    ids::Uuid,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
fn id() -> Result<String, Error> {
    Uuid::generate()
        .map(|v| v.hyphenated())
        .map_err(|_| Error::Unavailable)
}
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    let (tenant, user) = match super::agent_trigger_http::authorize(runtime, identity) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let Some(workspace_id) = super::agent_trigger_http::route(request.path()) else {
        return failure(404, "not_found");
    };
    let input = match Input::parse(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_trigger"),
    };
    let key = match super::admin_instance_control::operation_id(request) {
        Ok(v) => v,
        Err(_) => return failure(422, "invalid_idempotency_key"),
    };
    let result = (|| {
        let database = Database::from_config(&runtime.database).map_err(|_| Error::Unavailable)?;
        let workspace = access::authorize_workspace(
            workspace_id,
            identity,
            &database,
            &runtime.opa,
            &runtime.roles,
        )
        .map_err(|_| Error::Forbidden)?;
        if workspace.tenant_id() != tenant || !workspace.may_write() {
            return Err(Error::Forbidden);
        }
        let requested = input.requested_session()?;
        if let Some(s) = requested {
            workspace
                .bind_session(s, &database)
                .map_err(|_| Error::Forbidden)?;
        }
        let check = || {
            super::agent_trigger_http::authorize(runtime, identity).ok()
                == Some((tenant.clone(), user.clone()))
                && access::authorize_workspace(
                    workspace_id,
                    identity,
                    &database,
                    &runtime.opa,
                    &runtime.roles,
                )
                .is_ok_and(|w| {
                    w.tenant_id() == tenant && w.path() == workspace.path() && w.may_write()
                })
                && requested.is_none_or(|s| workspace.bind_session(s, &database).is_ok())
        };
        let task = id()?;
        let run = id()?;
        // Preserve the historical queue response: new session IDs equal task IDs.
        let session = requested.unwrap_or(&task);
        let mut prepared = input.prepare(&runtime.routing, &workspace, &user, session)?;
        let Some(Value::Object(mut metadata)) = prepared.arguments.get("metadata").cloned() else {
            return Err(Error::Invalid);
        };
        metadata.insert("knative".into(), Value::Bool(false));
        prepared
            .arguments
            .insert("metadata".into(), Value::Object(metadata));
        let configuration = Object::from([
            ("backend".into(), Value::String("queue".into())),
            ("routing".into(), prepared.routing.to_value()),
        ]);
        let response = Object::from([
            ("success".into(), Value::Bool(true)),
            ("task_id".into(), Value::String(task.clone())),
            ("session_id".into(), Value::String(session.into())),
            ("workspace_id".into(), Value::String(workspace_id.into())),
            (
                "agent".into(),
                Value::String(
                    text(&prepared.arguments, "agent_type")?
                        .ok_or(Error::Invalid)?
                        .into(),
                ),
            ),
            ("knative".into(), Value::Bool(false)),
            ("routing".into(), prepared.routing.to_value()),
            ("workers_notified".into(), Value::from(0_u64)),
            (
                "task_status".into(),
                Value::String("waiting_for_worker".into()),
            ),
            (
                "message".into(),
                Value::String("Task saved for a connected worker to claim.".into()),
            ),
        ]);
        let scope = Scope {
            tenant: &tenant,
            user: &user,
            workspace: workspace_id,
            key: &key,
        };
        let plan = Object::from([("backend".into(), Value::String("queue".into()))]);
        let admitted = agent_trigger_admit::admit_queue(
            &runtime.database,
            Admission {
                scope,
                workspace: &workspace,
                task: &task,
                session,
                run: &run,
                input: &input,
                routing: &runtime.routing,
                configuration: &configuration,
                plan: &plan,
                now,
            },
            check,
            &response,
        )?;
        let Some(Value::Object(mut response)) = admitted.record.get("result").cloned() else {
            return Err(Error::Unavailable);
        };
        let mut failed = false;
        if admitted.inserted && check() {
            let task = AgentTask::from_prepared(&prepared, &task, now, |candidate| {
                candidate == workspace_id
            })
            .map_err(|_| Error::Invalid)?;
            let profiles = |tenant: &str, slug: &str| database.worker_profile(tenant, slug);
            let owns = |tenant: &str, worker: &str, workspace: &str| {
                database
                    .worker_owns(tenant, worker, workspace)
                    .map_err(|_| ())
            };
            let notifier = resume_notify::Notifier {
                registry: &runtime.workers,
                profiles: &profiles,
                owns: &owns,
            };
            match notifier.publish_task(&workspace, &task) {
                Ok(workers) if !workers.is_empty() => {
                    response.insert("workers_notified".into(), Value::from(workers.len() as u64));
                    response.insert("task_status".into(), Value::String("dispatched".into()));
                    response.insert(
                        "message".into(),
                        Value::String(format!("Task dispatched to {} worker(s)", workers.len())),
                    );
                }
                Ok(_) => {}
                Err(_) => failed = true,
            }
            failed |= runtime.execution_publisher.publish(&task).is_err();
        }
        if !check() {
            return Err(Error::Forbidden);
        }
        Ok((response, failed))
    })();
    let mut response = match result {
        Ok((v, failed)) => {
            let mut r = no_store(Response::json(200, &Value::Object(v)));
            if failed {
                r.headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            r
        }
        Err(Error::Invalid) => failure(422, "invalid_trigger"),
        Err(Error::Forbidden) => failure(403, "trigger_forbidden"),
        Err(Error::Conflict) => failure(409, "trigger_conflict"),
        Err(Error::OutcomeUnknown) => failure(503, "trigger_outcome_unknown"),
        Err(_) => failure(503, "trigger_unavailable"),
    };
    response
        .headers
        .push(("X-CodeTether-Operation-Id".into(), key));
    response
}
