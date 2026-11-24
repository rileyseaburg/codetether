//! Attach the next shared review using verified recovery progress.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_prepare_observation::Observed,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        owner_identity::identities,
        publisher,
        pull_request::PullRequest,
        workflow::{Event, Phase, Stage, Status, Verdict},
    },
    json::{self, Object, Value},
};

/// None means the parent is not a recovery task; the ordinary review path applies.
pub fn attach(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Observed>, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    if snapshot.state.phase() != &Phase::Dispatch(Stage::Review) {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Some(Observed {
            snapshot,
            advanced: false,
        }));
    }
    let parent = snapshot.state.parent_task().to_owned();
    let task = one(
        &mut c,
        "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(&parent), Some(b.tenant)],
    )?
    .ok_or(Error::Conflict)?;
    let meta = object(&task, "metadata")?;
    if text(meta, "workflow_stage")? != Some("review_recovery") {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(None);
    }
    if snapshot.state.active_task() != parent || text(&task, "status")? != Some("completed") {
        return Err(Error::Conflict);
    }
    let old_owner = text(meta, "review_owner_id")?.ok_or(Error::Conflict)?;
    let old_attempt = positive(meta, "recovery_review_attempt")?;
    let links = rows(
        &mut c,
        "SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND owner_task_id=$4 AND owner_attempt=$5::bigint LIMIT 2",
        &[
            Some(b.tenant),
            Some(b.repository),
            Some(key),
            Some(old_owner),
            Some(&old_attempt.to_string()),
        ],
    )?;
    if links.len() != 1 {
        return Err(Error::Conflict);
    }
    let link = &links[0];
    let saved=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_workflow_review_targets t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),text(link,"parent_task_id")?])?.ok_or(Error::Conflict)?;
    if text(&saved, "gateway")? != Some(target.address.to_string().as_str()) {
        return Err(Error::Conflict);
    }
    let old_pr = PullRequest::from_snapshot(object(&saved, "snapshot")?.clone())
        .map_err(|_| Error::Conflict)?;
    let creation=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let remote = positive(&creation, "remote_task_id")?;
    if text(&creation, "gateway")? != Some(target.address.to_string().as_str()) {
        return Err(Error::Conflict);
    }
    super::forgejo_finalization_status::check_recovery(
        &mut c, b, key, &snapshot, link, &old_pr, remote,
    )?;
    let finished=one(&mut c,"SELECT jsonb_build_object('finished',r.status='completed' AND NOT EXISTS(SELECT 1 FROM task_runs x WHERE x.task_id=$1 AND x.status IN ('queued','running','needs_input'))) FROM forgejo_review_admissions a JOIN task_runs r ON r.id=a.run_id AND r.task_id=a.task_id AND r.tenant_id=a.tenant_id WHERE a.tenant_id=$2 AND a.task_id=$1 FOR SHARE OF a,r",&[Some(&parent),Some(b.tenant)])?.ok_or(Error::Conflict)?;
    if finished.get("finished") != Some(&Value::Bool(true)) {
        return Err(Error::Conflict);
    }
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = crate::forgejo::issue_plan::Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    if plan.clone_url != target.clone_url
        || plan.work_branch != old_pr.branch
        || plan.repository != b.repository
        || super::forgejo_recovery_runtime::paused(b.repository, plan.number)
        || super::forgejo_recovery_runtime::paused(b.repository, old_pr.number)
    {
        return Err(Error::Forbidden);
    }
    let terminal_id = format!(
        "owner-fix-terminal:{}:{}",
        snapshot.state.attempt(),
        snapshot.state.fix_round()
    );
    let event=one(&mut c,"SELECT jsonb_build_object('event',payload) FROM forgejo_workflow_events WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND event_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(&terminal_id)])?.ok_or(Error::Conflict)?;
    if event.get("event")
        != Some(
            &Event::Terminal {
                task: parent.clone(),
                status: Status::Completed,
                verdict: Verdict::Unknown,
                review_owner: false,
            }
            .to_value(),
        )
    {
        return Err(Error::Conflict);
    }
    let receipt=one(&mut c,"SELECT to_jsonb(o) FROM forgejo_recovery_outcomes o WHERE tenant_id=$1 AND task_id=$2 FOR SHARE",&[Some(b.tenant),Some(&parent)])?.ok_or(Error::Conflict)?;
    let outcome = object(&receipt, "outcome")?;
    if text(&receipt, "owner_task_id")? != Some(old_owner)
        || positive(&receipt, "attempt")? != old_attempt
        || text(outcome, "recovery_task_id")? != Some(&parent)
        || outcome.get("recovery_reconciled") != Some(&Value::Bool(true))
        || outcome.iter().any(|(k, v)| meta.get(k) != Some(v))
    {
        return Err(Error::Conflict);
    }
    let validation = text(outcome, "recovery_state")? == Some("validation_review");
    let head = if validation {
        old_pr.head_sha.as_str()
    } else if text(outcome, "recovery_state")? == Some("new_head_review") {
        let head = text(outcome, "recovery_head")?.ok_or(Error::Conflict)?;
        if head.eq_ignore_ascii_case(&old_pr.head_sha) {
            return Err(Error::Conflict);
        }
        head
    } else {
        return Err(Error::Conflict);
    };
    let (owner_id, workflow) =
        identities(b.repository, old_pr.number, head).map_err(|_| Error::Conflict)?;
    if !validation && text(outcome, "recovery_next_owner")? != Some(&owner_id) {
        return Err(Error::Conflict);
    }
    let workspace_id = text(link, "owner_workspace_id")?.ok_or(Error::Conflict)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), Some(workspace_id)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize_owner(&workspace)?;
    let owner=one(&mut c,"SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND id=$2 AND workspace_id=$3 FOR SHARE",&[Some(b.tenant),Some(&owner_id),Some(workspace_id)])?.ok_or(Error::Conflict)?;
    let owner_meta = object(&owner, "metadata")?;
    let attempt = if owner_meta.contains_key("review_attempt") {
        positive(owner_meta, "review_attempt")?
    } else {
        1
    };
    if text(&owner, "agent_type")? != Some("review_aggregate")
        || text(owner_meta, "source")? != Some("forgejo-review-owner")
        || owner_meta.get("review_owner") != Some(&Value::Bool(true))
        || text(owner_meta, "repo")? != Some(b.repository)
        || owner_meta.get("pr_number") != Some(&old_pr.number.into())
        || text(owner_meta, "pr_head_sha")? != Some(head)
        || text(owner_meta, "branch_name")? != Some(&old_pr.branch)
        || text(owner_meta, "review_workflow_id")? != Some(&workflow)
        || (validation && attempt != old_attempt.checked_add(1).ok_or(Error::Conflict)?)
    {
        return Err(Error::Conflict);
    }
    let client = Client::new(target.address, target.token, b.repository, remote)
        .map_err(|_| Error::Invalid)?;
    let mut denied = None;
    let current = client.bound_review_head(old_pr.number, head, || {
        authorize_owner(&workspace).map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    });
    if let Some(e) = denied {
        return Err(e);
    }
    let pr = current.map_err(|_| Error::Unavailable)?.0;
    if pr.branch != old_pr.branch {
        return Err(Error::Conflict);
    }
    c.query("INSERT INTO forgejo_workflow_review_targets(tenant_id,repository,delivery_key,parent_task_id,gateway,snapshot) VALUES($1,$2,$3,$4,$5,$6::jsonb)",&[Some(b.tenant),Some(b.repository),Some(key),Some(&parent),Some(&target.address.to_string()),Some(&json::encode(&Value::Object(pr.snapshot()))) ]).map_err(|_|Error::Unavailable)?;
    c.query("INSERT INTO forgejo_workflow_owner_reviews(tenant_id,repository,delivery_key,parent_task_id,owner_task_id,owner_workspace_id,owner_attempt) VALUES($1,$2,$3,$4,$5,$6,$7::bigint)",&[Some(b.tenant),Some(b.repository),Some(key),Some(&parent),Some(&owner_id),Some(workspace_id),Some(&attempt.to_string())]).map_err(|_|Error::Unavailable)?;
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
            event: &Event::Dispatched(owner_id),
        }),
        &mut authorize,
    )?;
    authorize_owner(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Some(Observed {
        snapshot,
        advanced: true,
    }))
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Conflict),
    }
}
fn positive(row: &Object, key: &str) -> Result<u64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Conflict),
        _ => Err(Error::Conflict),
    }
}
