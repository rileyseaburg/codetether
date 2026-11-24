//! Pin a review target for each completed code/fix parent. This is selection,
//! not admission: the reviewer must still validate the exact head before work.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_workflow_journal as journal,
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        issue_plan::Plan,
        publisher,
        pull_request::PullRequest,
        workflow::{Phase, Stage},
    },
    json::{self, Object, Value},
};
pub fn resolve(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<PullRequest, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let state = journal::advance_on(&mut c, b, key, None, &mut authorize)?.state;
    if state.phase() != &Phase::Dispatch(Stage::Review) {
        return Err(Error::Conflict);
    }
    let parent = state.parent_task();
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 FOR SHARE",
        &[Some(parent)],
    )?
    .ok_or(Error::Conflict)?;
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Conflict);
    };
    if text(&task, "tenant_id")? != Some(b.tenant)
        || text(&task, "workspace_id")? != Some(b.workspace)
        || text(&task, "status")? != Some("completed")
        || text(meta, "source")? != Some("forgejo-webhook")
        || text(meta, "repo")? != Some(b.repository)
        || text(meta, "native_workflow_receipt")? != Some(key)
        || meta.get("workflow_attempt") != Some(&u64::from(state.attempt()).into())
        || !matches!(text(meta, "workflow_stage")?, Some("code" | "fix"))
    {
        return Err(Error::Forbidden);
    }
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    let creation=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let gateway = target.address.to_string();
    if text(&creation, "gateway")? != Some(&gateway)
        || plan.clone_url != target.clone_url
        || plan.repository != b.repository
        || meta.get("forgejo_agent_task_id") != creation.get("remote_task_id")
        || text(meta, "branch_name")? != Some(&plan.work_branch)
    {
        return Err(Error::Conflict);
    }
    let saved = one(
        &mut c,
        "SELECT to_jsonb(t) FROM forgejo_workflow_review_targets t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",
        &[Some(b.tenant), Some(b.repository), Some(key), Some(parent)],
    )?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    let pr = if let Some(saved) = saved {
        if text(&saved, "gateway")? != Some(&gateway) {
            return Err(Error::Conflict);
        }
        let Some(Value::Object(snapshot)) = saved.get("snapshot") else {
            return Err(Error::Conflict);
        };
        PullRequest::from_snapshot(snapshot.clone()).map_err(|_| Error::Conflict)?
    } else {
        let remote = match creation.get("remote_task_id") {
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
            _ => return Err(Error::Conflict),
        };
        let client = Client::new(target.address, target.token, b.repository, remote)
            .map_err(|_| Error::Invalid)?;
        let mut denied = None;
        let mut check = || {
            authorize(&workspace).map_err(|e| {
                denied = Some(e);
                publisher::Error::Unavailable
            })
        };
        let result = if plan.pull_request > 0 {
            client
                .bound_pull_request(plan.pull_request, &plan.work_branch, &mut check)
                .map(Some)
        } else {
            client.find_open_pull_request(&plan.work_branch, &mut check)
        };
        if let Some(error) = denied {
            return Err(error);
        }
        let pr = result
            .map_err(|_| Error::Unavailable)?
            .ok_or(Error::Conflict)?;
        if text(meta, "workflow_stage")? == Some("fix")
            && text(meta, "pr_head_sha")?
                .is_some_and(|head| head.eq_ignore_ascii_case(&pr.head_sha))
        {
            return Err(Error::Conflict);
        }
        c.query("INSERT INTO forgejo_workflow_review_targets(tenant_id,repository,delivery_key,parent_task_id,gateway,snapshot) VALUES($1,$2,$3,$4,$5,$6::jsonb)",&[Some(b.tenant),Some(b.repository),Some(key),Some(parent),Some(&gateway),Some(&json::encode(&Value::Object(pr.snapshot())))]).map_err(|_|Error::Unavailable)?;
        pr
    };
    if !pr.open
        || pr.branch != plan.work_branch
        || (plan.pull_request > 0 && pr.number != plan.pull_request)
    {
        return Err(Error::Conflict);
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(pr)
}
