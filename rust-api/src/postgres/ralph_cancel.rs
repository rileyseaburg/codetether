//! Stop or delete a Ralph run with child tasks and leases under the dispatch lock.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    queue_runs,
};
use crate::{
    execution::AgentTask,
    http::{Request, Response},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
use std::collections::BTreeMap;
pub fn route(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/ralph/runs/")?
            .strip_suffix("/cancel")?,
    )
}
pub fn handle<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    control(runtime, request, identity, now, false)
}
pub fn delete<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
) -> Response {
    control(runtime, request, identity, now, true)
}
fn control<A>(
    runtime: &Runtime<A>,
    request: &Request,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
    deleting: bool,
) -> Response {
    let services = Services {
        database: &runtime.database,
        opa: &runtime.opa,
        roles: &runtime.roles,
    };
    let scope = || {
        queue_runs::authorize(
            identity,
            &services,
            if deleting {
                "ralph:delete"
            } else {
                "ralph:write"
            },
        )
    };
    let (tenant, user) = match scope() {
        Ok(v) => v,
        Err(r) => return r,
    };
    let method = if deleting { "DELETE" } else { "POST" };
    if request.method != method {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), method.into()));
        return r;
    }
    if request.target.contains('?') || !request.body.is_empty() {
        return failure(422, "invalid_cancellation");
    }
    let candidate = if deleting {
        request
            .path()
            .strip_prefix("/v1/ralph/runs/")
            .and_then(crate::conversations::worker_sync_http::segment)
    } else {
        route(request.path())
    };
    let Some(id) = candidate else {
        return failure(404, "not_found");
    };
    let result = (|| {
        let mut c = runtime.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let Some(initial) = one(
            &mut c,
            "SELECT jsonb_build_object('workspace',workspace_id) FROM ralph_runs WHERE id=$1 AND tenant_id=$2",
            &[Some(&id), Some(&tenant)],
        )?
        else {
            return Ok(None);
        };
        let workspace = text(&initial, "workspace")?.ok_or(Error::Forbidden)?;
        let binding = runtime.authorize_rule_workspace(identity, workspace)?;
        if binding.tenant_id() != tenant {
            return Err(Error::Forbidden);
        }
        one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR SHARE",&[Some(workspace),Some(&tenant),Some(binding.path())])?.ok_or(Error::Forbidden)?;
        let Some(mut run) = one(
            &mut c,
            "SELECT CASE WHEN octet_length(to_jsonb(r)::text)>900000 THEN jsonb_build_object('oversized',true) ELSE to_jsonb(r) END FROM ralph_runs r WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR UPDATE",
            &[Some(&id), Some(&tenant), Some(workspace)],
        )?
        else {
            return Ok(None);
        };
        let status = text(&run, "status")?.ok_or(Error::Invalid)?.to_owned();
        if !matches!(status.as_str(), "pending" | "running" | "cancelled")
            && !(deleting && matches!(status.as_str(), "completed" | "failed"))
        {
            return Err(Error::Conflict);
        }
        let Some(Value::Array(mut stories)) = run.remove("story_results") else {
            return Err(Error::Invalid);
        };
        let mut tasks = BTreeMap::new();
        for story in &stories {
            let Value::Object(story) = story else {
                return Err(Error::Invalid);
            };
            if let Some(task) = text(story, "task_id")? {
                let story_id = text(story, "story_id")?.ok_or(Error::Invalid)?;
                if let Some(old) = tasks.insert(task.to_owned(), story_id.to_owned())
                    && old != story_id
                {
                    return Err(Error::Conflict);
                }
            }
        }
        if tasks.len() > 1000 {
            return Err(Error::Invalid);
        }
        let date = now.isoformat();
        let mut changed = Vec::new();
        for (task_id, story_id) in tasks {
            let Some(task) = one(
                &mut c,
                "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 FOR UPDATE",
                &[Some(&task_id)],
            )?
            else {
                continue;
            };
            let Some(Value::Object(metadata)) = task.get("metadata") else {
                return Err(Error::Forbidden);
            };
            if text(&task, "tenant_id")? != Some(&tenant)
                || text(&task, "workspace_id")? != Some(workspace)
                || text(metadata, "ralph_run_id")? != Some(&id)
                || text(metadata, "story_id")? != Some(&story_id)
            {
                return Err(Error::Forbidden);
            }
            let active = rows(
                &mut c,
                "SELECT jsonb_build_object('id',id,'tenant_id',tenant_id) FROM task_runs WHERE task_id=$1 AND status IN ('queued','running','needs_input') ORDER BY id LIMIT 2 FOR UPDATE",
                &[Some(&task_id)],
            )?;
            if active.len() > 1
                || active
                    .iter()
                    .any(|r| text(r, "tenant_id") != Ok(Some(tenant.as_str())))
            {
                return Err(Error::Conflict);
            }
            if matches!(text(&task, "status")?, Some("completed" | "failed")) {
                if !active.is_empty() {
                    return Err(Error::Conflict);
                }
                continue;
            }
            if !matches!(
                text(&task, "status")?,
                Some(
                    "pending"
                        | "queued"
                        | "assigned"
                        | "running"
                        | "working"
                        | "in_progress"
                        | "cancelled"
                )
            ) {
                return Err(Error::Conflict);
            }
            c.query("UPDATE task_runs SET status='cancelled',completed_at=$2::timestamptz,updated_at=$2::timestamptz,lease_owner=NULL,lease_expires_at=NULL WHERE task_id=$1 AND status IN ('queued','running','needs_input')",&[Some(&task_id),Some(&date)]).map_err(|_|Error::Unavailable)?;
            let task=one(&mut c,"WITH changed AS (UPDATE tasks SET status='cancelled',completed_at=COALESCE(completed_at,$2::timestamptz),updated_at=$2::timestamptz WHERE id=$1 RETURNING *) SELECT to_jsonb(changed) FROM changed",&[Some(&task_id),Some(&date)])?.ok_or(Error::Conflict)?;
            super::decision_audit::settle_task(&mut c, &tenant, &task_id)?;
            changed.push(AgentTask::from_row(&task, now).map_err(|_| Error::Invalid)?);
        }
        if deleting {
            one(&mut c,"WITH removed AS (DELETE FROM ralph_runs WHERE id=$1 RETURNING id) SELECT to_jsonb(removed) FROM removed",&[Some(&id)])?.ok_or(Error::Conflict)?;
        } else {
            for story in &mut stories {
                let Value::Object(story) = story else {
                    return Err(Error::Invalid);
                };
                if matches!(text(story, "status")?, Some("pending" | "running")) {
                    story.insert("status".into(), Value::String("failed".into()));
                    story.insert("error".into(), Value::String("Ralph run cancelled".into()));
                    story.insert("completed_at".into(), Value::String(date.clone()));
                }
            }
            let Some(Value::Array(mut logs)) = run.remove("logs") else {
                return Err(Error::Invalid);
            };
            if status != "cancelled" {
                logs.push(Value::Object(Object::from([
                    ("timestamp".into(), Value::String(date.clone())),
                    ("type".into(), Value::String("info".into())),
                    (
                        "message".into(),
                        Value::String("Run cancelled by user".into()),
                    ),
                ])));
            }
            let stories = json::encode(&Value::Array(stories));
            let logs = json::encode(&Value::Array(logs));
            if stories.len() + logs.len() > 900000 {
                return Err(Error::Invalid);
            }
            one(&mut c,"WITH changed AS (UPDATE ralph_runs SET status='cancelled',completed_at=COALESCE(completed_at,$2::timestamptz),story_results=$3::jsonb,logs=$4::jsonb WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&id),Some(&date),Some(&stories),Some(&logs)])?.ok_or(Error::Conflict)?;
        }
        if scope().map_err(|_| Error::Forbidden)? != (tenant.clone(), user.clone()) {
            return Err(Error::Forbidden);
        }
        let current = runtime.authorize_rule_workspace(identity, workspace)?;
        if current.tenant_id() != tenant || current.path() != binding.path() {
            return Err(Error::Forbidden);
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok(Some(changed))
    })();
    match result {
        Ok(Some(tasks)) => {
            let mut response = no_store(Response::json(
                200,
                &Value::Object(Object::from([
                    (
                        "status".into(),
                        Value::String(if deleting { "deleted" } else { "cancelled" }.into()),
                    ),
                    ("run_id".into(), Value::String(id)),
                ])),
            ));
            let failures = tasks
                .iter()
                .filter(|t| runtime.execution_publisher.publish(t).is_err())
                .count();
            if failures > 0 {
                response.headers.push((
                    "X-CodeTether-Publication-Errors".into(),
                    failures.to_string(),
                ));
            }
            response
        }
        Ok(None) => failure(404, "ralph_run_not_found"),
        Err(Error::Conflict) => failure(400, "ralph_run_not_cancelable"),
        Err(Error::Forbidden) => failure(403, "forbidden"),
        Err(Error::OutcomeUnknown) => failure(
            503,
            if deleting {
                "deletion_outcome_unknown"
            } else {
                "cancellation_outcome_unknown"
            },
        ),
        Err(_) => failure(503, "ralph_cancellation_unavailable"),
    }
}
