//! Manual and scheduled cron dispatch with current identity, workspace, and budget admission.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    conversations::Database,
    cronjob_dispatch::{self, Trigger},
    execution_claim::{Error, command, one},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs::authorize,
};
use crate::{
    conversations::resume_notify,
    http::{Request, Response},
    ids::Uuid,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn route(path: &str) -> Option<String> {
    let suffix = path
        .strip_prefix("/v1/cronjobs/")?
        .strip_suffix("/trigger")?;
    crate::conversations::worker_sync_http::segment(
        suffix.strip_prefix("internal/").unwrap_or(suffix),
    )
}
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    let scheduled = request.path().starts_with("/v1/cronjobs/internal/");
    let (tenant, user) = match authorize(
        identity,
        &Services {
            database: &runtime.database,
            opa: &runtime.opa,
            roles: &runtime.roles,
        },
        "cronjobs:write",
    ) {
        Ok(scope) => scope,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_cron_trigger");
    }
    let Some(id) = route(request.path()) else {
        return failure(404, "not_found");
    };
    let lookup = (|| {
        let mut conn = runtime.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let row = one(
            &mut conn,
            "SELECT jsonb_build_object('workspace',COALESCE(NULLIF(task_template->>'workspace_id',''),NULLIF(task_template->>'codebase_id',''))) FROM cronjobs WHERE deletion_requested_at IS NULL AND id::text=$1 AND tenant_id=$2",
            &[Some(&id), Some(&tenant)],
        )?;
        command(&mut conn, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(row)
    })();
    let row = match lookup {
        Ok(Some(row)) => row,
        Ok(None) => return failure(404, "cronjob_not_found"),
        Err(_) => return failure(503, "cronjob_unavailable"),
    };
    let Some(Value::String(workspace)) = row.get("workspace") else {
        return failure(422, "cronjob_workspace_required");
    };
    let binding = match runtime.authorize_rule_workspace(identity, workspace) {
        Ok(binding) => binding,
        Err(Error::Forbidden) => return failure(403, "workspace_forbidden"),
        Err(_) => return failure(503, "workspace_unavailable"),
    };
    if let Some(response) = super::finops_guard::handle(request, identity, &runtime.database, now) {
        return response;
    }
    let (Ok(run), Ok(task)) = (Uuid::generate(), Uuid::generate()) else {
        return failure(503, "identifier_unavailable");
    };
    let run = run.hyphenated();
    let task = task.hyphenated();
    let publish = |task: &crate::execution::AgentTask| {
        let notification = Database::from_config(&runtime.database)
            .map_err(|_| ())
            .and_then(|db| {
                let profiles = |tenant: &str, slug: &str| db.worker_profile(tenant, slug);
                let owns = |tenant: &str, worker: &str, workspace: &str| {
                    db.worker_owns(tenant, worker, workspace).map_err(|_| ())
                };
                resume_notify::Notifier {
                    registry: &runtime.workers,
                    profiles: &profiles,
                    owns: &owns,
                }
                .publish_task(&binding, task)
                .map(|_| ())
                .map_err(|_| ())
            });
        let event = runtime.execution_publisher.publish(task);
        notification.and(event)
    };
    match cronjob_dispatch::dispatch(
        &runtime.database,
        &runtime.routing,
        cronjob_dispatch::Request {
            workspace: &binding,
            job_id: &id,
            run_id: &run,
            task_id: &task,
            now,
            trigger: if scheduled {
                Trigger::Scheduled
            } else {
                Trigger::Manual
            },
            user_id: if scheduled { None } else { Some(&user) },
        },
        &publish,
    ) {
        Ok(Some(result)) => no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                (
                    "message".into(),
                    Value::String("Cronjob triggered successfully".into()),
                ),
                ("job_id".into(), Value::String(id)),
                ("task_id".into(), Value::String(task)),
                ("run_id".into(), Value::String(run)),
                ("routing".into(), result.routing),
                (
                    "next_run_at".into(),
                    Value::String(result.next_run_at.isoformat()),
                ),
                (
                    "notification_failed".into(),
                    Value::Bool(result.publication.is_err()),
                ),
            ])),
        )),
        Ok(None) => failure(409, "cronjob_not_dispatched"),
        Err(Error::Forbidden) => failure(403, "cronjob_dispatch_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_cronjob_configuration"),
        Err(error) => no_store(Response::json(
            503,
            &Value::Object(Object::from([
                (
                    "error".into(),
                    Value::String(
                        if error == Error::OutcomeUnknown {
                            "cronjob_dispatch_outcome_unknown"
                        } else {
                            "cronjob_dispatch_failed"
                        }
                        .into(),
                    ),
                ),
                ("task_id".into(), Value::String(task)),
                ("run_id".into(), Value::String(run)),
            ])),
        )),
    }
}
