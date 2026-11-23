//! Atomic, owner-authorized cancellation, serialized with worker claims/completions.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    execution::{AgentTask, store::Publisher},
    http::{Request, Response},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    publisher: &impl Publisher,
) -> Response {
    let (tenant, user) = match super::queue_runs::authorize(identity, &services, "tasks:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(id) = request
        .path()
        .strip_prefix("/v1/automation/tasks/")
        .and_then(crate::conversations::worker_sync_http::segment)
    else {
        return failure(422, "invalid_cancellation");
    };
    if request.method != "DELETE" {
        return failure(405, "method_not_allowed");
    }
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_cancellation");
    }
    let result = (|| {
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        one(
            &mut c,
            "SELECT jsonb_build_object('tenant',set_config('app.current_tenant_id',$1,true))",
            &[Some(&tenant)],
        )?;
        let Some(task) = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(&id), Some(&tenant)],
        )?
        else {
            return Ok(None);
        };
        // Do not select only owned runs: that could cancel a different user's newer work.
        let Some(latest) = one(
            &mut c,
            "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1 FOR UPDATE",
            &[Some(&id)],
        )?
        else {
            return Ok(None);
        };
        if text(&latest, "tenant_id")? != Some(&tenant) || text(&latest, "user_id")? != Some(&user)
        {
            return Ok(None);
        }
        if !matches!(
            text(&task, "status")?,
            Some("pending" | "assigned" | "running" | "queued")
        ) || !matches!(text(&latest, "status")?, Some("queued" | "running"))
        {
            return Err(Error::Conflict);
        }
        let active = rows(
            &mut c,
            "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status IN ('queued','running','needs_input') ORDER BY id LIMIT 2 FOR UPDATE",
            &[Some(&id)],
        )?;
        if active.len() != 1 || active[0].get("id") != latest.get("id") {
            return Err(Error::Conflict);
        }
        let run = text(&latest, "id")?.ok_or(Error::Unavailable)?;
        let date = now.isoformat();
        one(&mut c,"WITH changed AS (UPDATE task_runs SET status='cancelled',completed_at=$4::timestamptz,updated_at=$4::timestamptz,lease_owner=NULL,lease_expires_at=NULL WHERE id=$1 AND tenant_id=$2 AND user_id=$3 AND status IN ('queued','running') RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(run),Some(&tenant),Some(&user),Some(&date)])?.ok_or(Error::Conflict)?;
        let task=one(&mut c,"WITH changed AS (UPDATE tasks SET status='cancelled',completed_at=$3::timestamptz,updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(changed) FROM changed",&[Some(&id),Some(&tenant),Some(&date)])?.ok_or(Error::Conflict)?;
        super::decision_audit::settle_task(&mut c, &tenant, &id)?;
        let task = AgentTask::from_row(&task, now).map_err(|_| Error::Unavailable)?;
        // Recheck authorization immediately before committing, including unchanged scope.
        match super::queue_runs::authorize(identity, &services, "tasks:write") {
            Ok(scope) if scope == (tenant.clone(), user.clone()) => (),
            _ => return Err(Error::Forbidden),
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok::<_, Error>(Some(task))
    })();
    match result {
        Ok(Some(task)) => {
            let mut r = no_store(Response::json(
                200,
                &Value::Object(Object::from([
                    ("task_id".into(), Value::String(id)),
                    ("status".into(), Value::String("cancelled".into())),
                    (
                        "message".into(),
                        Value::String("Task has been cancelled".into()),
                    ),
                ])),
            ));
            if super::loop_completion::record(services.database, &tenant, &task, now).is_err() {
                r.headers
                    .push(("X-CodeTether-Loop-Feedback-Error".into(), "true".into()));
            }
            if publisher.publish(&task).is_err() {
                r.headers
                    .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
            }
            r
        }
        Ok(None) => failure(404, "task_not_found"),
        Err(Error::Conflict) => failure(409, "task_not_cancelable"),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::OutcomeUnknown) => failure(503, "cancellation_outcome_unknown"),
        Err(_) => failure(503, "automation_unavailable"),
    }
}
