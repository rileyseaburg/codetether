//! Explicit manual retry, with new run identity and atomic old-lease revocation.
use super::{
    Transaction,
    conversation_runtime::Runtime,
    execution_claim::{Error, command, one, rows, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    execution::AgentTask,
    http::{Request, Response},
    ids::Uuid,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub fn task_id(path: &str) -> Option<String> {
    crate::conversations::worker_sync_http::segment(
        path.strip_prefix("/v1/agent/tasks/")?
            .strip_suffix("/requeue")?,
    )
}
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
    let (tenant, user) = match super::queue_runs::authorize(identity, &services, "tasks:write") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    let Some(id) = task_id(request.path()) else {
        return failure(422, "invalid_task");
    };
    if !request.body.is_empty() || request.target.contains('?') {
        return failure(422, "invalid_requeue_request");
    }
    let key = match super::admin_instance_control::operation_id(request) {
        Ok(k) => k,
        Err(_) => return failure(422, "invalid_idempotency_key"),
    };
    let result = (|| {
        let mut c = runtime.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let Some(task) = one(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            &[Some(&id), Some(&tenant)],
        )?
        else {
            return Ok(None);
        };
        if let Some(workspace) =
            text(&task, "workspace_id")?.filter(|s| !matches!(*s, "" | "global" | "__pending__"))
        {
            one(&mut c,"SELECT jsonb_build_object('id',id) FROM workspaces WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(workspace),Some(&tenant)])?.ok_or(Error::Forbidden)?;
            super::knative_cleanup::check_new_work(&mut c, &tenant, workspace)?;
        }
        if let Some(old) = one(
            &mut c,
            "SELECT to_jsonb(o) FROM task_requeue_operations o WHERE tenant_id=$1 AND user_id=$2 AND operation_key=$3 FOR UPDATE",
            &[Some(&tenant), Some(&user), Some(&key)],
        )? {
            if text(&old, "task_id")? != Some(&id) {
                return Err(Error::Conflict);
            }
            let Some(Value::Object(response)) = old.get("response") else {
                return Err(Error::Unavailable);
            };
            return Ok(Some((response.clone(), None)));
        }
        if !matches!(text(&task, "status")?, Some("running" | "failed")) {
            return Err(Error::Conflict);
        }
        let active = rows(
            &mut c,
            "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status IN ('queued','running','needs_input') ORDER BY id LIMIT 2 FOR UPDATE",
            &[Some(&id)],
        )?;
        if active.len() > 1
            || active.iter().any(|r| {
                text(r, "tenant_id")
                    .ok()
                    .flatten()
                    .is_some_and(|t| t != tenant)
            })
        {
            return Err(Error::Conflict);
        }
        let latest = one(
            &mut c,
            "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1 FOR UPDATE",
            &[Some(&id)],
        )?;
        if let Some(run) = &latest {
            if text(run, "tenant_id")?.is_some_and(|t| t != tenant) {
                return Err(Error::Forbidden);
            }
            if let Some(owner) = text(run, "user_id")? {
                one(
                    &mut c,
                    "SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2",
                    &[Some(owner), Some(&tenant)],
                )?
                .ok_or(Error::Forbidden)?;
            }
            if active.first().is_some_and(|a| a.get("id") != run.get("id")) {
                return Err(Error::Conflict);
            }
        }
        let budget = one(
            &mut c,
            include_str!("../../sql/finops_guard.sql"),
            &[Some(&tenant), Some(&now.isoformat())],
        )?
        .ok_or(Error::Forbidden)?;
        if budget.get("allowed") != Some(&Value::Bool(true)) {
            return Err(Error::Forbidden);
        }
        let mut metadata = match task.get("metadata") {
            Some(Value::Object(v)) => v.clone(),
            None | Some(Value::Null) => Object::new(),
            _ => return Err(Error::Invalid),
        };
        let attempts = match metadata.get("attempts") {
            None => 1,
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        }
        .checked_add(1)
        .filter(|n| *n <= i32::MAX as u64)
        .ok_or(Error::Invalid)?;
        metadata.insert("attempts".into(), attempts.into());
        metadata.insert("manual_requeue_at".into(), Value::String(now.isoformat()));
        let date = now.isoformat();
        let new_run = Uuid::generate()
            .map_err(|_| Error::Unavailable)?
            .hyphenated();
        let r=c.query("UPDATE task_runs SET status='cancelled',lease_owner=NULL,lease_expires_at=NULL,completed_at=$2::timestamptz,updated_at=$2::timestamptz,last_error='Superseded by manual requeue' WHERE task_id=$1 AND status IN ('queued','running','needs_input')",&[Some(&id),Some(&date)]).map_err(|_|Error::Unavailable)?;
        if !matches!(r.command.as_str(), "UPDATE 0" | "UPDATE 1") {
            return Err(Error::Conflict);
        }
        if let Some(latest) = &latest {
            one(
                &mut c,
                include_str!("../../sql/manual_requeue_run.sql"),
                &[
                    Some(&new_run),
                    Some(&id),
                    Some(&tenant),
                    text(latest, "id")?,
                    Some(&date),
                ],
            )?
            .ok_or(Error::Unavailable)?;
        } else {
            one(&mut c,"WITH r AS (INSERT INTO task_runs(id,task_id,tenant_id,status,priority,created_at,updated_at) SELECT $1,id,tenant_id,'queued',priority,$3::timestamptz,$3::timestamptz FROM tasks WHERE id=$2 RETURNING id) SELECT to_jsonb(r) FROM r",&[Some(&new_run),Some(&id),Some(&date)])?.ok_or(Error::Unavailable)?;
        }
        let message = format!("Manually requeued (attempt {attempts})");
        let changed=one(&mut c,"WITH t AS (UPDATE tasks SET status='pending',worker_id=NULL,started_at=NULL,completed_at=NULL,result=NULL,retry_available_at=NULL,error=$3,metadata=$4::jsonb,updated_at=$5::timestamptz WHERE id=$1 AND tenant_id=$2 RETURNING *) SELECT to_jsonb(t) FROM t",&[Some(&id),Some(&tenant),Some(&message),Some(&json::encode(&Value::Object(metadata))),Some(&date)])?.ok_or(Error::Unavailable)?;
        let task = AgentTask::from_row(&changed, now).map_err(|_| Error::Unavailable)?;
        let response = Object::from([
            ("success".into(), Value::Bool(true)),
            ("task_id".into(), Value::String(id.clone())),
            ("run_id".into(), Value::String(new_run)),
            ("message".into(), Value::String(message)),
        ]);
        c.query("INSERT INTO task_requeue_operations(tenant_id,user_id,operation_key,task_id,response) VALUES($1,$2,$3,$4,$5::jsonb)",&[Some(&tenant),Some(&user),Some(&key),Some(&id),Some(&json::encode(&Value::Object(response.clone())))]).map_err(|_|Error::Conflict)?;
        match super::queue_runs::authorize(identity, &services, "tasks:write") {
            Ok(scope) if scope == (tenant.clone(), user.clone()) => (),
            _ => return Err(Error::Forbidden),
        }
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        Ok::<_, Error>(Some((response, Some(task))))
    })();
    let mut r = match result {
        Ok(Some((response, task))) => {
            let mut r = no_store(Response::json(200, &Value::Object(response)));
            if let Some(task) = task {
                let publication = runtime.execution_publisher.publish(&task);
                let notification = super::dispatch_create::notify(runtime, &tenant, &task);
                if publication.is_err() || notification.is_err() {
                    r.headers
                        .push(("X-CodeTether-Publication-Errors".into(), "1".into()));
                }
            }
            r
        }
        Ok(None) => failure(404, "task_not_found"),
        Err(Error::Conflict) => failure(409, "task_requeue_conflict"),
        Err(Error::Forbidden) => failure(403, "requeue_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_task_metadata"),
        Err(Error::OutcomeUnknown) => failure(503, "requeue_outcome_unknown"),
        Err(_) => failure(503, "requeue_unavailable"),
    };
    r.headers.push(("X-CodeTether-Operation-Id".into(), key));
    r
}
