//! Attach a workflow to an existing shared review owner without mutating it.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_prepare_observation::Observed,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        issue_plan::Plan,
        owner_identity::identities,
        publisher,
        pull_request::PullRequest,
        workflow::{Event, Phase, Stage},
    },
    json::{Object, Value},
};

pub fn attach(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    owner_workspace: &str,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    let fresh = snapshot.state.phase() == &Phase::Dispatch(Stage::Review);
    if !fresh
        && !matches!(
            snapshot.state.phase(),
            Phase::Wait(Stage::Review)
                | Phase::Cancel {
                    stage: Stage::Review,
                    ..
                }
        )
    {
        return Err(Error::Conflict);
    }
    let parent = snapshot.state.parent_task().to_owned();
    let parent_task=one(&mut c,"SELECT to_jsonb(t) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' AND r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND t.tenant_id=$2 AND t.workspace_id=$3 AND t.status='completed' AND r.status='completed' AND t.metadata->>'native_workflow_receipt'=$4 FOR SHARE OF t,r",&[Some(&parent),Some(b.tenant),Some(b.workspace),Some(key)])?.ok_or(Error::Conflict)?;
    let Some(Value::Object(parent_meta)) = parent_task.get("metadata") else {
        return Err(Error::Conflict);
    };
    if parent_meta.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
        || !matches!(text(parent_meta, "workflow_stage")?, Some("code" | "fix"))
        || text(parent_meta, "source")? != Some("forgejo-webhook")
        || text(parent_meta, "repo")? != Some(b.repository)
    {
        return Err(Error::Conflict);
    }
    let saved=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_workflow_review_targets t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(&parent)])?.ok_or(Error::Conflict)?;
    if text(&saved, "gateway")? != Some(target.address.to_string().as_str()) {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(record)) = saved.get("snapshot") else {
        return Err(Error::Conflict);
    };
    let pr = PullRequest::from_snapshot(record.clone()).map_err(|_| Error::Conflict)?;
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    if plan.clone_url != target.clone_url
        || plan.work_branch != pr.branch
        || super::forgejo_recovery_runtime::paused(b.repository, plan.number)
        || super::forgejo_recovery_runtime::paused(b.repository, pr.number)
    {
        return Err(Error::Forbidden);
    }
    let (owner_id, workflow_id) =
        identities(b.repository, pr.number, &pr.head_sha).map_err(|_| Error::Conflict)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(owner_workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize_owner(&workspace)?;
    let owner=one(&mut c,"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR SHARE",&[Some(&owner_id),Some(b.tenant),Some(owner_workspace)])?.ok_or(Error::Conflict)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Conflict);
    };
    if text(meta, "source")? != Some("forgejo-review-owner")
        || meta.get("review_owner") != Some(&Value::Bool(true))
        || text(meta, "repo")? != Some(b.repository)
        || meta.get("pr_number") != Some(&pr.number.into())
        || text(meta, "pr_head_sha")? != Some(&pr.head_sha)
        || text(meta, "branch_name")? != Some(&pr.branch)
        || text(meta, "review_workflow_id")? != Some(&workflow_id)
        || text(&owner, "agent_type")? != Some("review_aggregate")
    {
        return Err(Error::Conflict);
    }
    let attempt = match meta.get("review_attempt") {
        None => 1,
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    if attempt == 0 || attempt > i64::MAX as u64 {
        return Err(Error::Conflict);
    }
    if fresh {
        let client = Client::new(target.address, target.token, b.repository, 1)
            .map_err(|_| Error::Invalid)?;
        let mut denied = None;
        let current = client.bound_review_head(pr.number, &pr.head_sha, || {
            authorize_owner(&workspace).map_err(|e| {
                denied = Some(e);
                publisher::Error::Unavailable
            })
        });
        if let Some(error) = denied {
            return Err(error);
        }
        if current.map_err(|_| Error::Unavailable)?.0.branch != pr.branch {
            return Err(Error::Conflict);
        }
        c.query("INSERT INTO forgejo_workflow_owner_reviews(tenant_id,repository,delivery_key,parent_task_id,owner_task_id,owner_workspace_id,owner_attempt) VALUES($1,$2,$3,$4,$5,$6,$7::bigint)",&[Some(b.tenant),Some(b.repository),Some(key),Some(&parent),Some(&owner_id),Some(owner_workspace),Some(&attempt.to_string())]).map_err(|_|Error::Unavailable)?;
        snapshot = journal::advance_on(
            &mut c,
            b,
            key,
            Some(Delivery {
                id: &format!(
                    "review:{}:{}",
                    snapshot.state.attempt(),
                    snapshot.state.fix_round()
                ),
                expected_revision: snapshot.revision,
                event: &Event::Dispatched(owner_id.clone()),
            }),
            &mut authorize,
        )?;
    } else {
        if snapshot.state.active_task() != owner_id {
            return Err(Error::Conflict);
        }
        let link=one(&mut c,"SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(&parent)])?.ok_or(Error::Conflict)?;
        if text(&link, "owner_task_id")? != Some(&owner_id)
            || text(&link, "owner_workspace_id")? != Some(owner_workspace)
            || link.get("owner_attempt") != Some(&attempt.into())
        {
            return Err(Error::Conflict);
        }
    }
    authorize_owner(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed {
        snapshot,
        advanced: fresh,
    })
}
