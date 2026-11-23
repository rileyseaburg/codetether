//! Storage phase of workspace removal. The lifecycle coordinator must tear down
//! local/remote runtimes before calling this operation; this module does no I/O
//! outside PostgreSQL; workspace_remove_http provides the authorized endpoint.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows},
    usage::Config,
};
use crate::{conversations::access::WorkspaceBinding, json::Value};

/// Purge a quiescent workspace and its task/run/session data atomically.
/// A verified authorization callback is checked again immediately before commit.
/// Missing or changed bindings fail closed; an uncertain commit is never retried.
pub fn remove(
    config: &Config,
    workspace: &WorkspaceBinding,
    mut authorize: impl FnMut() -> bool,
) -> Result<(), Error> {
    if !workspace.may_write() || !authorize() {
        return Err(Error::Forbidden);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let scope = [Some(workspace.id()), Some(workspace.tenant_id())];
    let parent = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 AND path=$3 FOR UPDATE",
        &[scope[0], scope[1], Some(workspace.path())],
    )?
    .ok_or(Error::Forbidden)?;
    if parent.get("agent_port").is_some_and(|v| *v != Value::Null)
        || matches!(parent.get("agent_config"),Some(Value::Object(o)) if o.get("runtime").is_some_and(|v| *v != Value::Null))
    {
        return Err(Error::Conflict);
    }
    // The parent FK lock prevents concurrent new tasks/sessions. Lock children
    // before checking ownership or status; native run writers lock their task.
    for sql in [
        "SELECT to_jsonb(t) FROM tasks t WHERE workspace_id=$1 ORDER BY id FOR UPDATE",
        "SELECT to_jsonb(s) FROM sessions s WHERE workspace_id=$1 ORDER BY id FOR UPDATE",
        "SELECT to_jsonb(w) FROM workspace_watch_controls w WHERE workspace_id=$1 FOR UPDATE",
    ] {
        for row in rows(&mut c, sql, &[scope[0]])? {
            if row.get("tenant_id") != Some(&Value::String(workspace.tenant_id().into())) {
                return Err(Error::Forbidden);
            }
            if row.get("status").is_some_and(|v| !matches!(v,Value::String(s) if matches!(s.as_str(),"completed"|"failed"|"cancelled")))
                || row.get("knative_service_name").is_some_and(|v| *v != Value::Null)
            {
                return Err(Error::Conflict);
            }
        }
    }
    for row in rows(
        &mut c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id IN (SELECT id FROM tasks WHERE workspace_id=$1) ORDER BY id FOR UPDATE",
        &[scope[0]],
    )? {
        if row.get("tenant_id") != Some(&Value::String(workspace.tenant_id().into())) {
            return Err(Error::Forbidden);
        }
        if !matches!(row.get("status"),Some(Value::String(s)) if matches!(s.as_str(),"completed"|"failed"|"cancelled"))
            || row.get("lease_owner").is_some_and(|v| *v != Value::Null)
        {
            return Err(Error::Conflict);
        }
    }
    // These workflows retain recovery state and may still hold remote resources.
    for sql in [
        "SELECT jsonb_build_object('busy',true) FROM interactive_session_operations WHERE workspace_id=$1 AND status<>'completed' LIMIT 1",
        "SELECT jsonb_build_object('busy',true) FROM agent_trigger_operations WHERE workspace_id=$1 AND status<>'completed' LIMIT 1",
        "SELECT jsonb_build_object('busy',true) FROM knative_cleanup_operations WHERE workspace_id=$1 AND phase<>'completed' LIMIT 1",
    ] {
        if one(&mut c, sql, &[scope[0]])?.is_some() {
            return Err(Error::Conflict);
        }
    }
    // task_runs has no task foreign key in the inherited schema. Delete it
    // explicitly so run audits cascade and no undeliverable run remains behind.
    one(
        &mut c,
        "WITH removed AS (DELETE FROM task_runs WHERE task_id IN (SELECT id FROM tasks WHERE workspace_id=$1 AND tenant_id=$2) RETURNING id) SELECT jsonb_build_object('count',count(*)) FROM removed",
        &scope,
    )?;
    one(&mut c,
        "WITH removed AS (DELETE FROM workspaces WHERE id=$1 AND tenant_id=$2 RETURNING id) SELECT to_jsonb(removed) FROM removed",
        &scope)?.ok_or(Error::Conflict)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
