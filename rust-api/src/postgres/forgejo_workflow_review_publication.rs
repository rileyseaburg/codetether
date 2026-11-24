//! Bridge workflow review completion to the existing durable review publisher.
//! Hold the workflow lock across delivery; its receipt survives a later journal
//! commit failure and can be replayed without a second remote review.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_issue_plans::Target,
    forgejo_prepare_observation::Observed,
    forgejo_review_delivery::{self, Destination},
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        issue_plan::Plan,
        pull_request::PullRequest,
        review,
        workflow::{Event, Phase, Status, Verdict},
    },
    json::{Object, Value},
};
pub fn publish(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    if snapshot.state.phase()
        != &(Phase::PublishReview {
            recovery_owner: false,
        })
    {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let task = snapshot.state.review_task().to_owned();
    let event=one(&mut c,"SELECT jsonb_build_object('event',payload) FROM forgejo_workflow_events WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND payload->>0='terminal' AND payload->>1=$4 ORDER BY revision DESC LIMIT 1",&[Some(b.tenant),Some(b.repository),Some(key),Some(&task)])?.ok_or(Error::Conflict)?;
    let verdict = match Event::from_value(event.get("event").ok_or(Error::Conflict)?)
        .map_err(|_| Error::Conflict)?
    {
        Event::Terminal {
            status: Status::Completed,
            verdict,
            review_owner: false,
            ..
        } => verdict,
        _ => return Err(Error::Conflict),
    };
    let saved=one(&mut c,"SELECT snapshot FROM forgejo_workflow_review_targets WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
    let pr = PullRequest::from_snapshot(saved).map_err(|_| Error::Conflict)?;
    let creation=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_task_creation t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let remote = match creation.get("remote_task_id") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let plan=one(&mut c,"SELECT plan FROM forgejo_issue_plans WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    let plan = Plan::from_object(&plan).map_err(|_| Error::Conflict)?;
    if text(&creation, "gateway")? != Some(target.address.to_string().as_str())
        || plan.clone_url != target.clone_url
        || pr.branch != plan.work_branch
    {
        return Err(Error::Conflict);
    }
    if super::forgejo_recovery_runtime::paused(b.repository, pr.number)
        || super::forgejo_recovery_runtime::paused(b.repository, plan.number)
    {
        return Err(Error::Forbidden);
    }
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(b.workspace), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    // The publisher already locks each current task. Do not reacquire that lock
    // through this connection; validate its supplied row against our snapshot.
    let mut check = |row: &Object| -> Result<(), Error> {
        authorize(&workspace)?;
        let Some(Value::Object(m)) = row.get("metadata") else {
            return Err(Error::Conflict);
        };
        if text(row, "id")? != Some(&task)
            || text(row, "workspace_id")? != Some(b.workspace)
            || text(m, "native_workflow_receipt")? != Some(key)
            || m.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
            || text(m, "parent_task_id")? != Some(snapshot.state.parent_task())
            || text(m, "pr_head_sha")? != Some(&pr.head_sha)
            || text(m, "branch_name")? != Some(&pr.branch)
        {
            return Err(Error::Conflict);
        }
        let result = text(row, "result")?.unwrap_or("");
        if result.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let current = match review::verdict(result) {
            Some("APPROVED") => Verdict::Approved,
            Some("CHANGES_REQUESTED") => Verdict::ChangesRequested,
            Some("BLOCKED") => Verdict::Blocked,
            _ => Verdict::Unknown,
        };
        if current != verdict {
            return Err(Error::Conflict);
        }
        Ok(())
    };
    let destination = Destination {
        binding: super::forgejo_transcript::Binding {
            tenant: b.tenant,
            task: &task,
            repository: b.repository,
            remote_task: remote,
        },
        address: target.address,
        issue: pr.number,
    };
    forgejo_review_delivery::deliver(config, &destination, target.token, &mut check)?;
    let next = journal::advance_on(
        &mut c,
        b,
        key,
        Some(Delivery {
            id: &format!(
                "review-published:{}:{}",
                snapshot.state.attempt(),
                snapshot.state.fix_round()
            ),
            expected_revision: snapshot.revision,
            event: &Event::Published(verdict),
        }),
        &mut authorize,
    )?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed {
        snapshot: next,
        advanced: true,
    })
}
