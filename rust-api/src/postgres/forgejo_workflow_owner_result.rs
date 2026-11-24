//! Consume only the attached owner's published decision and delivery receipts.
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
        owner_identity::identities,
        pull_request::PullRequest,
        workflow::{Event, Phase, Stage, Status, Verdict},
    },
    json::{Object, Value},
};

pub fn observe(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
    authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    step(config, b, key, target, false, authorize, authorize_owner)
}
pub fn publish(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
    authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    step(config, b, key, target, true, authorize, authorize_owner)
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
fn step(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    target: &Target<'_>,
    publishing: bool,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    let expected = if publishing {
        Phase::PublishReview {
            recovery_owner: true,
        }
    } else {
        Phase::Wait(Stage::Review)
    };
    if snapshot.state.phase() != &expected {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let parent = snapshot.state.parent_task();
    let link=one(&mut c,"SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(parent)])?.ok_or(Error::Conflict)?;
    let owner_id = text(&link, "owner_task_id")?.ok_or(Error::Conflict)?;
    if owner_id != snapshot.state.active_task()
        || (publishing && owner_id != snapshot.state.review_task())
    {
        return Err(Error::Conflict);
    }
    let workspace_id = text(&link, "owner_workspace_id")?.ok_or(Error::Conflict)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(workspace_id), Some(b.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize_owner(&workspace)?;
    let saved=one(&mut c,"SELECT to_jsonb(t) FROM forgejo_workflow_review_targets t WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(parent)])?.ok_or(Error::Conflict)?;
    if text(&saved, "gateway")? != Some(target.address.to_string().as_str()) {
        return Err(Error::Conflict);
    }
    let Some(Value::Object(record)) = saved.get("snapshot") else {
        return Err(Error::Conflict);
    };
    let pr = PullRequest::from_snapshot(record.clone()).map_err(|_| Error::Conflict)?;
    let (id, workflow) =
        identities(b.repository, pr.number, &pr.head_sha).map_err(|_| Error::Conflict)?;
    if id != owner_id {
        return Err(Error::Conflict);
    }
    let owner=one(&mut c,"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 AND workspace_id=$3 FOR SHARE",&[Some(owner_id),Some(b.tenant),Some(workspace_id)])?.ok_or(Error::Conflict)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Conflict);
    };
    let attempt = positive(&link, "owner_attempt")?;
    if text(&owner, "agent_type")? != Some("review_aggregate")
        || text(meta, "source")? != Some("forgejo-review-owner")
        || meta.get("review_owner") != Some(&Value::Bool(true))
        || text(meta, "repo")? != Some(b.repository)
        || meta.get("pr_number") != Some(&pr.number.into())
        || text(meta, "pr_head_sha")? != Some(&pr.head_sha)
        || text(meta, "branch_name")? != Some(&pr.branch)
        || text(meta, "review_workflow_id")? != Some(&workflow)
        || (match meta.get("review_attempt") {
            None => attempt != 1,
            Some(_) => positive(meta, "review_attempt")? != attempt,
        })
    {
        return Err(Error::Conflict);
    }
    if !publishing
        && matches!(
            text(&owner, "status")?,
            Some("working" | "pending" | "running")
        )
    {
        authorize_owner(&workspace)?;
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let row=one(&mut c,"SELECT to_jsonb(d) FROM forgejo_review_decisions d WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint FOR SHARE",&[Some(b.tenant),Some(owner_id),Some(&attempt.to_string())])?.ok_or(Error::Conflict)?;
    if text(&row, "state")? != Some("published")
        || text(&row, "review_state")? != Some("delivered")
        || text(&row, "status_state")? != Some("delivered")
        || text(&row, "review_gateway")? != Some(target.address.to_string().as_str())
        || text(&row, "repository")? != Some(b.repository)
        || positive(&row, "pr_number")? != pr.number
        || text(&row, "head_sha")? != Some(&pr.head_sha)
        || meta.get("review_published") != Some(&Value::Bool(true))
        || positive(meta, "review_attempt")? != attempt
    {
        return Err(Error::Conflict);
    }
    positive(&row, "review_id")?;
    positive(&row, "status_id")?;
    let Some(Value::Object(decision)) = row.get("decision") else {
        return Err(Error::Conflict);
    };
    let label = text(decision, "verdict")?.ok_or(Error::Conflict)?;
    let verdict = match label {
        "APPROVED" => Verdict::Approved,
        "CHANGES_REQUESTED" => Verdict::ChangesRequested,
        "BLOCKED" => Verdict::Blocked,
        _ => return Err(Error::Conflict),
    };
    let status = if verdict == Verdict::Blocked {
        Status::Failed
    } else {
        Status::Completed
    };
    if text(&owner, "status")?
        != Some(if status == Status::Failed {
            "failed"
        } else {
            "completed"
        })
        || text(meta, "review_verdict")? != Some(label)
        || text(&owner, "result")?
            != Some(
                format!(
                    "{label}\n\n{}",
                    text(decision, "detail")?.ok_or(Error::Conflict)?
                )
                .as_str(),
            )
    {
        return Err(Error::Conflict);
    }
    if publishing {
        let terminal_id = format!(
            "owner-review-terminal:{}:{}",
            snapshot.state.attempt(),
            snapshot.state.fix_round()
        );
        let terminal=one(&mut c,"SELECT jsonb_build_object('event',payload) FROM forgejo_workflow_events WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND event_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(&terminal_id)])?.ok_or(Error::Conflict)?;
        let expected = Event::Terminal {
            task: owner_id.into(),
            status,
            verdict,
            review_owner: true,
        };
        if terminal.get("event") != Some(&expected.to_value()) {
            return Err(Error::Conflict);
        }
    }
    let event = if publishing {
        Event::Published(verdict)
    } else {
        Event::Terminal {
            task: owner_id.into(),
            status,
            verdict,
            review_owner: true,
        }
    };
    let event_id = format!(
        "owner-review-{}:{}:{}",
        if publishing { "published" } else { "terminal" },
        snapshot.state.attempt(),
        snapshot.state.fix_round()
    );
    snapshot = journal::advance_on(
        &mut c,
        b,
        key,
        Some(Delivery {
            id: &event_id,
            expected_revision: snapshot.revision,
            event: &event,
        }),
        &mut authorize,
    )?;
    authorize_owner(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed {
        snapshot,
        advanced: true,
    })
}
