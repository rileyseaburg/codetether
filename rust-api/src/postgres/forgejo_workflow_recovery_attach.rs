//! Attach fix dispatch to the independently admitted shared-owner recovery.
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
        owner_identity::identities,
        pull_request::PullRequest,
        workflow::{Event, Phase, Stage, Status, Verdict},
    },
    json::{Object, Value},
};

pub fn attach(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    step(
        config,
        b,
        key,
        target,
        Operation::Attach,
        &mut authorize,
        &mut authorize_owner,
    )
}

pub fn observe(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    step(
        config,
        b,
        key,
        target,
        Operation::Observe,
        &mut authorize,
        &mut authorize_owner,
    )
}

enum Operation<'a> {
    Attach,
    Observe,
    Cancel(&'a crate::timestamp::Timestamp),
}

pub fn cancel(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    now: &crate::timestamp::Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
    authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    step(
        config,
        b,
        key,
        target,
        Operation::Cancel(now),
        authorize,
        authorize_owner,
    )
}

fn step(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    operation: Operation<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    let observing = matches!(operation, Operation::Observe);
    let cancelling = matches!(operation, Operation::Cancel(_));
    if (observing && snapshot.state.phase() != &Phase::Wait(Stage::Fix))
        || (cancelling
            && !matches!(
                snapshot.state.phase(),
                Phase::Cancel {
                    stage: Stage::Fix,
                    ..
                }
            ))
    {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let fresh = snapshot.state.phase() == &Phase::Dispatch(Stage::Fix);
    if !fresh
        && !matches!(
            snapshot.state.phase(),
            Phase::Wait(Stage::Fix)
                | Phase::Cancel {
                    stage: Stage::Fix,
                    ..
                }
        )
    {
        return Err(Error::Conflict);
    }
    if !matches!(
        snapshot.state.review_verdict(),
        Some(Verdict::Blocked | Verdict::ChangesRequested)
    ) {
        return Err(Error::Conflict);
    }
    let link = one(&mut c, "SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4", &[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
    let owner_id = text(&link, "owner_task_id")?.ok_or(Error::Conflict)?;
    if owner_id != snapshot.state.review_task() {
        return Err(Error::Conflict);
    }
    let attempt = match link.get("owner_attempt") {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        &[Some(b.tenant), text(&link, "owner_workspace_id")?],
    )?
    .ok_or(Error::Forbidden)?;
    authorize_owner(&workspace)?;
    let saved = one(&mut c,"SELECT to_jsonb(t) FROM forgejo_workflow_review_targets t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
    if text(&saved, "gateway")? != Some(target.address.to_string().as_str()) {
        return Err(Error::Conflict);
    }
    let pr = PullRequest::from_snapshot(object(&saved, "snapshot")?.clone())
        .map_err(|_| Error::Conflict)?;
    let (canonical, workflow) =
        identities(b.repository, pr.number, &pr.head_sha).map_err(|_| Error::Conflict)?;
    let owner = one(&mut c,"SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND id=$2 AND workspace_id=$3 FOR SHARE",&[Some(b.tenant),Some(owner_id),text(&link,"owner_workspace_id")?])?.ok_or(Error::Conflict)?;
    let meta = object(&owner, "metadata")?;
    if canonical != owner_id
        || text(&owner, "agent_type")? != Some("review_aggregate")
        || text(meta, "source")? != Some("forgejo-review-owner")
        || meta.get("review_owner") != Some(&Value::Bool(true))
        || text(meta, "repo")? != Some(b.repository)
        || meta.get("pr_number") != Some(&pr.number.into())
        || text(meta, "pr_head_sha")? != Some(&pr.head_sha)
        || text(meta, "branch_name")? != Some(&pr.branch)
        || text(meta, "review_workflow_id")? != Some(&workflow)
    {
        return Err(Error::Conflict);
    }
    let creation=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = crate::forgejo::issue_plan::Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    if text(&creation, "gateway")? != Some(target.address.to_string().as_str())
        || plan.repository != b.repository
        || plan.clone_url != target.clone_url
        || plan.work_branch != pr.branch
        // Pause gates new attachment, not observation or cancellation of work
        // this workflow already owns. Identity and binding checks still apply.
        || (fresh
            && (super::forgejo_recovery_runtime::paused(b.repository, plan.number)
                || super::forgejo_recovery_runtime::paused(b.repository, pr.number)))
    {
        return Err(Error::Forbidden);
    }
    let work_key = format!("forgejo-review-recovery:{owner_id}:{attempt}");
    let admission = one(
        &mut c,
        "SELECT to_jsonb(a) FROM forgejo_review_admissions a WHERE tenant_id=$1 AND work_key=$2 AND parent_task_id=$3 FOR SHARE",
        &[Some(b.tenant), Some(&work_key), Some(owner_id)],
    )?;
    let Some(admission) = admission else {
        if !fresh {
            return Err(Error::Conflict);
        }
        authorize_owner(&workspace)?;
        journal::advance_on(&mut c, b, key, None, &mut authorize)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    };
    let task_id = text(&admission, "task_id")?.ok_or(Error::Conflict)?;
    let task=one(&mut c,"SELECT to_jsonb(t) FROM tasks t JOIN task_runs r ON r.id=$3 AND r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.tenant_id=$1 AND t.id=$2 FOR UPDATE OF t,r",&[Some(b.tenant),Some(task_id),text(&admission,"run_id")?])?.ok_or(Error::Conflict)?;
    let request = object(&admission, "request")?;
    let metadata = object(&task, "metadata")?;
    if text(&task, "workspace_id")? != Some(b.workspace)
        || text(&task, "agent_type")? != Some("build")
        || text(metadata, "workflow_stage")? != Some("review_recovery")
        || text(metadata, "source")? != Some("forgejo-webhook")
        || text(metadata, "review_owner_id")? != Some(owner_id)
        || metadata.get("recovery_review_attempt") != Some(&attempt.into())
        || text(metadata, "repo")? != Some(b.repository)
        || metadata.get("pr_number") != Some(&pr.number.into())
        || text(metadata, "pr_head_sha")? != Some(&pr.head_sha)
        || text(metadata, "branch_name")? != Some(&pr.branch)
        || metadata.get("issue_number") != Some(&plan.number.into())
        || metadata.get("recovery_native_request") != creation.get("remote_task_id")
        || request.get("native_task") != creation.get("remote_task_id")
        || request.get("issue") != Some(&plan.number.into())
        || text(request, "repository")? != Some(b.repository)
        || text(request, "head")? != Some(&pr.head_sha)
    {
        return Err(Error::Conflict);
    }
    for (saved, live) in [
        ("workspace", "workspace_id"),
        ("prompt", "prompt"),
        ("title", "title"),
        ("model", "model"),
    ] {
        if request.get(saved) != task.get(live) {
            return Err(Error::Conflict);
        }
    }
    if object(request, "metadata")?
        .iter()
        .any(|(k, v)| metadata.get(k) != Some(v))
    {
        return Err(Error::Conflict);
    }
    if let Operation::Cancel(now) = operation {
        if snapshot.state.active_task() != task_id {
            return Err(Error::Conflict);
        }
        let advanced = cancel_unclaimed(&mut c, b, &task, &admission, now)?;
        if advanced {
            snapshot = journal::advance_on(
                &mut c,
                b,
                key,
                Some(Delivery {
                    id: &format!(
                        "owner-fix-cancelled:{}:{}",
                        snapshot.state.attempt(),
                        snapshot.state.fix_round()
                    ),
                    expected_revision: snapshot.revision,
                    event: &Event::Cancelled,
                }),
                &mut authorize,
            )?;
        }
        authorize_owner(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed { snapshot, advanced });
    }
    if observing {
        if snapshot.state.active_task() != task_id {
            return Err(Error::Conflict);
        }
        let event = terminal(&mut c, b, &task, &admission, owner_id, attempt, &pr)?;
        let advanced = event.is_some();
        if let Some(event) = event {
            snapshot = journal::advance_on(
                &mut c,
                b,
                key,
                Some(Delivery {
                    id: &format!(
                        "owner-fix-terminal:{}:{}",
                        snapshot.state.attempt(),
                        snapshot.state.fix_round()
                    ),
                    expected_revision: snapshot.revision,
                    event: &event,
                }),
                &mut authorize,
            )?;
        }
        authorize_owner(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed { snapshot, advanced });
    }
    if fresh {
        snapshot = journal::advance_on(
            &mut c,
            b,
            key,
            Some(Delivery {
                id: &format!(
                    "owner-fix:{}:{}",
                    snapshot.state.attempt(),
                    snapshot.state.fix_round()
                ),
                expected_revision: snapshot.revision,
                event: &Event::Dispatched(task_id.into()),
            }),
            &mut authorize,
        )?;
    } else if snapshot.state.active_task() != task_id {
        return Err(Error::Conflict);
    }
    authorize_owner(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed {
        snapshot,
        advanced: fresh,
    })
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Error::Conflict),
    }
}

fn terminal(
    c: &mut super::Session,
    b: &Binding<'_>,
    task: &Object,
    admission: &Object,
    owner: &str,
    attempt: u64,
    pr: &PullRequest,
) -> Result<Option<Event>, Error> {
    let status = match text(task, "status")? {
        Some("completed") => Status::Completed,
        Some("failed") => Status::Failed,
        Some("cancelled") => Status::Cancelled,
        _ => return Ok(None),
    };
    let id = text(task, "id")?.ok_or(Error::Conflict)?;
    let runs = rows(
        c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND (id=$2 OR status IN ('queued','running','needs_input')) ORDER BY id LIMIT 3 FOR SHARE",
        &[Some(id), text(admission, "run_id")?],
    )?;
    if runs.len() != 1
        || runs[0].get("id") != admission.get("run_id")
        || text(&runs[0], "tenant_id")? != Some(b.tenant)
        || runs[0].get("status") != task.get("status")
    {
        return Err(Error::Conflict);
    }
    let Some(receipt) = one(
        c,
        "SELECT to_jsonb(o) FROM forgejo_recovery_outcomes o WHERE tenant_id=$1 AND task_id=$2 FOR SHARE",
        &[Some(b.tenant), Some(id)],
    )?
    else {
        return Ok(None);
    };
    let outcome = object(&receipt, "outcome")?;
    let meta = object(task, "metadata")?;
    if text(&receipt, "owner_task_id")? != Some(owner)
        || receipt.get("attempt") != Some(&attempt.into())
        || text(outcome, "recovery_task_id")? != Some(id)
        || outcome.get("recovery_reconciled") != Some(&Value::Bool(true))
        || outcome.iter().any(|(k, v)| meta.get(k) != Some(v))
    {
        return Err(Error::Conflict);
    }
    match text(outcome, "recovery_state")? {
        Some("new_head_review") if status == Status::Completed => {
            let head = text(outcome, "recovery_head")?.ok_or(Error::Conflict)?;
            let (next, _) =
                identities(b.repository, pr.number, head).map_err(|_| Error::Conflict)?;
            if head.eq_ignore_ascii_case(&pr.head_sha)
                || text(outcome, "recovery_next_owner")? != Some(&next)
            {
                return Err(Error::Conflict);
            }
        }
        Some("validation_review") if status == Status::Completed => (),
        Some("needs_input") => {
            if status == Status::Completed {
                return Ok(Some(Event::Terminal {
                    task: id.into(),
                    status: Status::Failed,
                    verdict: Verdict::Unknown,
                    review_owner: false,
                }));
            }
        }
        _ => return Err(Error::Conflict),
    }
    Ok(Some(Event::Terminal {
        task: id.into(),
        status,
        verdict: Verdict::Unknown,
        review_owner: false,
    }))
}

fn cancel_unclaimed(
    c: &mut super::Session,
    b: &Binding<'_>,
    task: &Object,
    admission: &Object,
    now: &crate::timestamp::Timestamp,
) -> Result<bool, Error> {
    let id = text(task, "id")?.ok_or(Error::Conflict)?;
    let runs = rows(
        c,
        "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND (id=$2 OR status IN ('queued','running','needs_input')) ORDER BY id LIMIT 3 FOR UPDATE",
        &[Some(id), text(admission, "run_id")?],
    )?;
    if runs.len() != 1
        || runs[0].get("id") != admission.get("run_id")
        || text(&runs[0], "tenant_id")? != Some(b.tenant)
    {
        return Err(Error::Conflict);
    }
    let run = &runs[0];
    if matches!(
        text(task, "status")?,
        Some("completed" | "failed" | "cancelled")
    ) {
        if run.get("status") != task.get("status") {
            return Err(Error::Conflict);
        }
        return Ok(true);
    }
    if !matches!(text(task, "status")?, Some("pending" | "queued"))
        || text(run, "status")? != Some("queued")
        || text(run, "lease_owner")?.is_some()
        || text(run, "lease_expires_at")?.is_some()
    {
        return Ok(false);
    }
    let date = now.isoformat();
    c.query("UPDATE task_runs SET status='cancelled',completed_at=$3::timestamptz,updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2",&[text(run,"id")?,Some(b.tenant),Some(&date)]).map_err(|_|Error::Unavailable)?;
    c.query("UPDATE tasks SET status='cancelled',completed_at=COALESCE(completed_at,$3::timestamptz),updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2",&[Some(id),Some(b.tenant),Some(&date)]).map_err(|_|Error::Unavailable)?;
    super::decision_audit::settle_task(c, b.tenant, id)?;
    Ok(true)
}
