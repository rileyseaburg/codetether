//! Persist the terminal status intent before publication. Confirmation does not
//! finish the workflow: its terminal explanation must also be delivered first.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_workflow_journal as journal,
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        finalization::Finalization,
        issue_plan::Plan,
        publisher,
        workflow::{Phase, Status},
    },
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Projection {
    pub(super) attempt: String,
    pub(super) task: String,
    pub(super) remote: u64,
    pub(super) status: Status,
}
fn status_name(status: Status) -> &'static str {
    match status {
        Status::Completed => "completed",
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
    }
}
pub(super) fn checked(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(Projection, Object), Error> {
    let snapshot = journal::advance_on(c, b, key, None, &mut authorize)?;
    let Phase::Finalize { status, .. } = snapshot.state.phase() else {
        return Err(Error::Conflict);
    };
    let creation=one(c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let remote = match creation.get("remote_task_id") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let plan=one(c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    if text(&creation, "gateway")? != Some(target.address.to_string().as_str())
        || plan.clone_url != target.clone_url
        || plan.repository != b.repository
    {
        return Err(Error::Conflict);
    }
    let task = snapshot.state.active_task();
    if !task.is_empty() {
        let link = one(
            c,
            "SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4 AND owner_task_id=$5",
            &[
                Some(b.tenant),
                Some(b.repository),
                Some(key),
                Some(snapshot.state.parent_task()),
                Some(task),
            ],
        )?;
        let validation_task = if let Some(link) = link {
            let owner_workspace = text(&link, "owner_workspace_id")?.ok_or(Error::Conflict)?;
            let owner=one(c,"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR SHARE",&[Some(task),Some(b.tenant),Some(owner_workspace)])?.ok_or(Error::Forbidden)?;
            let Some(Value::Object(meta)) = owner.get("metadata") else {
                return Err(Error::Conflict);
            };
            let saved=one(c,"SELECT snapshot FROM forgejo_workflow_review_targets WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
            let pr = crate::forgejo::pull_request::PullRequest::from_snapshot(saved)
                .map_err(|_| Error::Conflict)?;
            let (id, workflow) =
                crate::forgejo::owner_identity::identities(b.repository, pr.number, &pr.head_sha)
                    .map_err(|_| Error::Conflict)?;
            if task != id
                || text(&owner, "agent_type")? != Some("review_aggregate")
                || text(meta, "source")? != Some("forgejo-review-owner")
                || meta.get("review_owner") != Some(&Value::Bool(true))
                || text(meta, "repo")? != Some(b.repository)
                || meta.get("pr_number") != Some(&pr.number.into())
                || text(meta, "pr_head_sha")? != Some(&pr.head_sha)
                || text(meta, "review_workflow_id")? != Some(&workflow)
            {
                return Err(Error::Conflict);
            }
            // The owner is shared and may have progressed to another review
            // attempt. Finalize this workflow from its recorded association and
            // journal, validating provenance on its own code/fix parent.
            snapshot.state.parent_task()
        } else {
            task
        };
        let row = one(
            c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 FOR SHARE",
            &[Some(validation_task)],
        )?
        .ok_or(Error::Conflict)?;
        let Some(Value::Object(metadata)) = row.get("metadata") else {
            return Err(Error::Conflict);
        };
        if text(&row, "tenant_id")? != Some(b.tenant)
            || text(&row, "workspace_id")? != Some(b.workspace)
            || text(metadata, "source")? != Some("forgejo-webhook")
            || text(metadata, "repo")? != Some(b.repository)
            || text(metadata, "native_workflow_receipt")? != Some(key)
            || metadata.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
            || metadata.get("forgejo_agent_task_id") != Some(&remote.into())
        {
            return Err(Error::Forbidden);
        }
    }
    let workspace = one(
        c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    Ok((
        Projection {
            attempt: snapshot.state.attempt().to_string(),
            task: task.into(),
            remote,
            status: *status,
        },
        workspace,
    ))
}
/// True means the exact terminal projection is confirmed. This is not a
/// `Finalized` workflow event and cannot skip the completion comment.
pub fn deliver(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let (projection, _) = checked(&mut c, b, key, target, &mut authorize)?;
    let gateway = target.address.to_string();
    let args = [
        Some(b.tenant),
        Some(b.repository),
        Some(key),
        Some(projection.attempt.as_str()),
    ];
    let existing = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_finalization_status t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint FOR UPDATE",
        &args,
    )?;
    let fresh = existing.is_none();
    if let Some(row) = existing {
        if text(&row, "gateway")? != Some(&gateway)
            || text(&row, "active_task_id")? != Some(&projection.task)
            || text(&row, "status")? != Some(status_name(projection.status))
            || row.get("remote_task_id") != Some(&projection.remote.into())
        {
            return Err(Error::Conflict);
        }
        if row
            .get("confirmed_at")
            .is_some_and(|value| value != &Value::Null)
        {
            command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
            return Ok(true);
        }
    } else {
        c.query("INSERT INTO forgejo_finalization_status(tenant_id,repository,delivery_key,attempt,gateway,remote_task_id,active_task_id,status) VALUES($1,$2,$3,$4::bigint,$5,$6::bigint,$7,$8)",&[args[0],args[1],args[2],args[3],Some(&gateway),Some(&projection.remote.to_string()),Some(&projection.task),Some(status_name(projection.status))]).map_err(|_|Error::Unavailable)?;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let (current, workspace) = checked(&mut c, b, key, target, &mut authorize)?;
    if current != projection {
        return Err(Error::Conflict);
    }
    let row=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_finalization_status t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint FOR UPDATE",&args)?.ok_or(Error::Conflict)?;
    if row
        .get("confirmed_at")
        .is_some_and(|value| value != &Value::Null)
    {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(true);
    }
    let client = Client::new(
        target.address,
        target.token,
        b.repository,
        projection.remote,
    )
    .map_err(|_| Error::Invalid)?;
    let intent =
        Finalization::new(&projection.task, projection.status).map_err(|_| Error::Invalid)?;
    let mut denied = None;
    let mut check = || {
        authorize(&workspace).map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    };
    let result = client
        .observe_finalization(&intent, &mut check)
        .and_then(|confirmed| {
            if confirmed {
                Ok(())
            } else if fresh {
                client.finalize_workflow(&intent, &mut check)
            } else {
                Err(publisher::Error::OutcomeUnknown)
            }
        });
    if let Some(error) = denied {
        return Err(error);
    }
    result.map_err(|e| match e {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    })?;
    authorize(&workspace)?;
    c.query("UPDATE forgejo_finalization_status SET confirmed_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND attempt=$4::bigint",&args).map_err(|_|Error::OutcomeUnknown)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(true)
}
