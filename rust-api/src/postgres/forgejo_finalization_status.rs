//! Persist the terminal status intent before publication. Confirmation does not
//! finish the workflow: its terminal explanation must also be delivered first.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows, text},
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
            "SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4 AND (owner_task_id=$5 OR owner_task_id=$6)",
            &[
                Some(b.tenant),
                Some(b.repository),
                Some(key),
                Some(snapshot.state.parent_task()),
                Some(task),
                Some(snapshot.state.review_task()),
            ],
        )?;
        let mut source_round = snapshot.state.fix_round();
        let validation_task = if let Some(link) = link {
            let owner_id = text(&link, "owner_task_id")?.ok_or(Error::Conflict)?;
            let owner_workspace = text(&link, "owner_workspace_id")?.ok_or(Error::Conflict)?;
            let owner=one(c,"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR SHARE",&[Some(owner_id),Some(b.tenant),Some(owner_workspace)])?.ok_or(Error::Forbidden)?;
            let Some(Value::Object(meta)) = owner.get("metadata") else {
                return Err(Error::Conflict);
            };
            let saved=one(c,"SELECT snapshot FROM forgejo_workflow_review_targets WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
            let pr = crate::forgejo::pull_request::PullRequest::from_snapshot(saved)
                .map_err(|_| Error::Conflict)?;
            let (id, workflow) =
                crate::forgejo::owner_identity::identities(b.repository, pr.number, &pr.head_sha)
                    .map_err(|_| Error::Conflict)?;
            if owner_id != id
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
            if task != owner_id {
                check_recovery(c, b, key, &snapshot, &link, &pr, remote)?;
                source_round = source_round.checked_sub(1).ok_or(Error::Conflict)?;
            }
            // The owner is shared and may have progressed to another review
            // attempt. Finalize this workflow from its recorded association and
            // journal, validating provenance on its own code/fix parent.
            snapshot.state.parent_task()
        } else {
            task
        };
        check_lineage(
            c,
            b,
            key,
            (validation_task, snapshot.state.attempt(), source_round),
            remote,
        )?;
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
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    deliver_source(config, b, key, target, false, authorize)
}
pub fn deliver_remediation(
    config: &Config,
    b: &Binding<'_>,
    head: &str,
    target: &super::forgejo_remediation_creation::Target<'_>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    let destination = Target {
        address: target.address,
        token: target.token,
        clone_url: "",
    };
    deliver_source(config, b, head, &destination, true, authorize)
}
pub(super) fn checked_source(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    remediation: bool,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(Projection, Object), Error> {
    if remediation {
        super::forgejo_remediation_finalization::checked(c, b, key, target.address, authorize)
    } else {
        checked(c, b, key, target, authorize)
    }
}
pub(super) fn advance_source(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    remediation: bool,
    delivery: Option<journal::Delivery<'_>>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<journal::Snapshot, Error> {
    if remediation {
        journal::advance_remediation_on(c, b, key, delivery, authorize)
    } else {
        journal::advance_on(c, b, key, delivery, authorize)
    }
}
fn deliver_source(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    remediation: bool,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let (projection, _) = checked_source(&mut c, b, key, target, remediation, &mut authorize)?;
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
    let (current, workspace) = checked_source(&mut c, b, key, target, remediation, &mut authorize)?;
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

// Finalization uses the attachment and source provenance, not metadata invented
// on a shared recovery task. It must not mutate that task to make it look local.
pub(super) fn check_recovery(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    snapshot: &journal::Snapshot,
    link: &Object,
    pr: &crate::forgejo::pull_request::PullRequest,
    remote: u64,
) -> Result<(), Error> {
    check_recovery_at(
        c,
        b,
        key,
        (
            snapshot.state.active_task(),
            snapshot.state.attempt(),
            snapshot.state.fix_round(),
        ),
        link,
        pr,
        remote,
    )
}
fn check_recovery_at(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    position: (&str, u32, u8),
    link: &Object,
    pr: &crate::forgejo::pull_request::PullRequest,
    remote: u64,
) -> Result<(), Error> {
    let (task_id, workflow_attempt, fix_round) = position;
    let owner = text(link, "owner_task_id")?.ok_or(Error::Conflict)?;
    let attempt = match link.get("owner_attempt") {
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or(Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let work_key = format!("forgejo-review-recovery:{owner}:{attempt}");
    let admission=one(c,"SELECT to_jsonb(a) FROM forgejo_review_admissions a WHERE tenant_id=$1 AND work_key=$2 AND parent_task_id=$3 AND task_id=$4 FOR SHARE",&[Some(b.tenant),Some(&work_key),Some(owner),Some(task_id)])?.ok_or(Error::Conflict)?;
    let task=one(c,"SELECT to_jsonb(t) FROM tasks t JOIN task_runs r ON r.id=$3 AND r.task_id=t.id AND r.tenant_id=t.tenant_id WHERE t.id=$1 AND t.tenant_id=$2 FOR SHARE OF t,r",&[Some(task_id),Some(b.tenant),text(&admission,"run_id")?])?.ok_or(Error::Conflict)?;
    let Some(Value::Object(meta)) = task.get("metadata") else {
        return Err(Error::Conflict);
    };
    let Some(Value::Object(request)) = admission.get("request") else {
        return Err(Error::Conflict);
    };
    let Some(Value::Object(saved_meta)) = request.get("metadata") else {
        return Err(Error::Conflict);
    };
    if text(&task, "workspace_id")? != Some(b.workspace)
        || text(&task, "agent_type")? != Some("build")
        || text(meta, "source")? != Some("forgejo-webhook")
        || text(meta, "workflow_stage")? != Some("review_recovery")
        || text(meta, "repo")? != Some(b.repository)
        || text(meta, "review_owner_id")? != Some(owner)
        || meta.get("recovery_review_attempt") != Some(&attempt.into())
        || meta.get("recovery_native_request") != Some(&remote.into())
        || meta.get("pr_number") != Some(&pr.number.into())
        || text(meta, "pr_head_sha")? != Some(&pr.head_sha)
        || text(meta, "branch_name")? != Some(&pr.branch)
        || saved_meta.iter().any(|(k, v)| meta.get(k) != Some(v))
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
    let event_id = format!("owner-fix:{}:{}", workflow_attempt, fix_round);
    let dispatched=one(c,"SELECT jsonb_build_object('event',payload) FROM forgejo_workflow_events WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND event_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(&event_id)])?.ok_or(Error::Conflict)?;
    if dispatched.get("event")
        != Some(&crate::forgejo::workflow::Event::Dispatched(task_id.into()).to_value())
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn check_lineage(
    c: &mut Session,
    b: &Binding<'_>,
    key: &str,
    position: (&str, u32, u8),
    remote: u64,
) -> Result<(), Error> {
    let (start, attempt, mut round) = position;
    let mut candidate = start.to_owned();
    loop {
        let row = one(
            c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(&candidate), Some(b.tenant)],
        )?
        .ok_or(Error::Forbidden)?;
        let Some(Value::Object(meta)) = row.get("metadata") else {
            return Err(Error::Conflict);
        };
        if text(&row, "workspace_id")? != Some(b.workspace)
            || text(meta, "source")? != Some("forgejo-webhook")
            || text(meta, "repo")? != Some(b.repository)
        {
            return Err(Error::Forbidden);
        }
        if text(meta, "workflow_stage")? != Some("review_recovery") {
            if text(meta, "native_workflow_receipt")? != Some(key)
                || meta.get("workflow_attempt") != Some(&u64::from(attempt).into())
                || meta.get("forgejo_agent_task_id") != Some(&remote.into())
            {
                return Err(Error::Forbidden);
            }
            return Ok(());
        }
        if round == 0 {
            return Err(Error::Conflict);
        }
        let prior = match meta.get("recovery_review_attempt") {
            Some(Value::Number(n)) => n.as_str(),
            _ => return Err(Error::Conflict),
        };
        let links = rows(
            c,
            "SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND owner_task_id=$4 AND owner_attempt=$5::bigint LIMIT 2",
            &[
                Some(b.tenant),
                Some(b.repository),
                Some(key),
                text(meta, "review_owner_id")?,
                Some(prior),
            ],
        )?;
        if links.len() != 1 {
            return Err(Error::Conflict);
        }
        let link = &links[0];
        let parent = text(link, "parent_task_id")?.ok_or(Error::Conflict)?;
        let saved=one(c,"SELECT snapshot FROM forgejo_workflow_review_targets WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(parent)])?.ok_or(Error::Conflict)?;
        let pr = crate::forgejo::pull_request::PullRequest::from_snapshot(saved)
            .map_err(|_| Error::Conflict)?;
        check_recovery_at(c, b, key, (&candidate, attempt, round), link, &pr, remote)?;
        candidate = parent.to_owned();
        round -= 1;
    }
}
