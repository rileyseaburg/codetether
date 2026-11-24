//! Validate remediation provenance for shared durable terminal publication.
use super::{
    Session,
    execution_claim::{Error, one, text},
    forgejo_finalization_status::Projection,
    forgejo_issue_inbox::Binding,
    forgejo_workflow_journal as journal,
};
use crate::{
    forgejo::{remediation::Request, workflow::Phase},
    json::{Object, Value},
};
use std::net::SocketAddr;

pub(super) fn checked(
    c: &mut Session,
    b: &Binding<'_>,
    head: &str,
    address: SocketAddr,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(Projection, Object), Error> {
    let snapshot = journal::advance_remediation_on(c, b, head, None, &mut authorize)?;
    let Phase::Finalize { status, .. } = snapshot.state.phase() else {
        return Err(Error::Conflict);
    };
    let creation=one(c,"SELECT to_jsonb(r) FROM forgejo_remediation_creation r WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3 FOR SHARE",&[Some(b.tenant),Some(b.repository),Some(head)])?.ok_or(Error::Conflict)?;
    if text(&creation, "gateway")? != Some(address.to_string().as_str()) {
        return Err(Error::Conflict);
    }
    let Some(Value::Number(n)) = creation.get("remote_task_id") else {
        return Err(Error::Conflict);
    };
    let remote = n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?;
    let task_id = snapshot.state.active_task();
    if !task_id.is_empty() {
        let row=one(c,"SELECT jsonb_build_object('task',to_jsonb(t),'run',to_jsonb(r)) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' AND r.task_id=t.id WHERE t.id=$1 FOR SHARE OF t,r",&[Some(task_id)])?.ok_or(Error::Conflict)?;
        let task = object(&row, "task")?;
        let run = object(&row, "run")?;
        let meta = object(task, "metadata")?;
        let fields=one(c,"SELECT request FROM forgejo_remediation_inbox WHERE tenant_id=$1 AND repository=$2 AND head_sha=$3",&[Some(b.tenant),Some(b.repository),Some(head)])?.ok_or(Error::Conflict)?;
        let request = Request::parse(fields).map_err(|_| Error::Conflict)?;
        if text(task, "tenant_id")? != Some(b.tenant)
            || text(task, "workspace_id")? != Some(b.workspace)
            || text(run, "tenant_id")? != Some(b.tenant)
            || text(run, "target_agent_name")? != Some(b.worker)
            || text(task, "agent_type")? != Some("build")
            || text(task, "model")? != Some(b.model)
            || text(run, "model_ref")? != Some(b.model)
            || text(meta, "source")? != Some("forgejo-pr-review")
            || text(meta, "workflow_stage")? != Some("remediate")
            || text(meta, "repo")? != Some(b.repository)
            || text(meta, "native_workflow_receipt")? != Some(head)
            || meta.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
            || meta.get("forgejo_agent_task_id") != Some(&remote.into())
            || text(meta, "pr_head_sha")? != Some(head)
            || meta.get("pr_number") != Some(&request.pull_request().into())
            || meta.get("provenance_verified") != Some(&Value::Bool(true))
            || meta.get("preserve_session_workspace") != Some(&Value::Bool(true))
            || request
                .claimed_metadata()
                .iter()
                .any(|(k, v)| meta.get(k) != Some(v))
            || text(task, "prompt")? != Some(request.prompt())
            || !matches!(
                text(task, "status")?,
                Some("completed" | "failed" | "cancelled")
            )
            || text(run, "status")? != text(task, "status")?
        {
            return Err(Error::Conflict);
        }
        if one(c,"SELECT jsonb_build_object('id',id) FROM task_runs WHERE task_id=$1 AND status IN ('queued','running','needs_input') LIMIT 1",&[Some(task_id)])?.is_some() {return Err(Error::Conflict);}
    }
    let workspace = one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(b.workspace)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    Ok((
        Projection {
            attempt: snapshot.state.attempt().to_string(),
            task: task_id.into(),
            remote,
            status: *status,
        },
        workspace,
    ))
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Error::Conflict),
    }
}
