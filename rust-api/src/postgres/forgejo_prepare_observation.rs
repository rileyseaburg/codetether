//! Advance direct stages from authoritative task/run state, never caller status.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_issue_inbox::Binding,
    forgejo_workflow_journal::{self as journal, Delivery, Snapshot},
    usage::Config,
};
use crate::{
    forgejo::workflow::{Event, Phase, Stage, Status, Verdict},
    json::{Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Observed {
    pub snapshot: Snapshot,
    pub advanced: bool,
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(value)) => Ok(value),
        _ => Err(Error::Conflict),
    }
}
pub fn observe(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    observe_stage(config, b, key, Stage::Prepare, None, authorize)
}
pub fn observe_code(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    observe_stage(config, b, key, Stage::Code, None, authorize)
}
pub fn observe_review(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    observe_stage(config, b, key, Stage::Review, None, authorize)
}
pub fn observe_fix(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    observe_stage(config, b, key, Stage::Fix, None, authorize)
}
/// Cancel only work that has not been claimed. Running work remains pending
/// until the worker cancellation protocol acknowledges termination.
pub fn cancel_pending(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    stage: Stage,
    now: &crate::timestamp::Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    observe_stage(config, b, key, stage, Some(now), authorize)
}
fn observe_stage(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    stage: Stage,
    cancel_at: Option<&crate::timestamp::Timestamp>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let (stage_name, agent_type) = match stage {
        Stage::Prepare => ("prepare", "clone_repo"),
        Stage::Code => ("code", "build"),
        Stage::Fix => ("fix", "build"),
        Stage::Review => ("review", "review"),
        _ => return Err(Error::Invalid),
    };
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    let waiting = matches!(snapshot.state.phase(),Phase::Wait(current) if *current==stage);
    let cancelling =
        matches!(snapshot.state.phase(),Phase::Cancel{stage:current,..} if *current==stage);
    if !waiting && !cancelling {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let task_id = snapshot.state.active_task().to_owned();
    let row=one(&mut c,"SELECT jsonb_build_object('task',to_jsonb(t),'run',to_jsonb(r)) FROM tasks t JOIN task_runs r ON r.id=t.metadata->>'workflow_run_id' WHERE t.id=$1 FOR UPDATE OF t,r",&[Some(&task_id)])?.ok_or(Error::Conflict)?;
    let task = object(&row, "task")?;
    let run = object(&row, "run")?;
    let metadata = object(task, "metadata")?;
    if text(task, "tenant_id")? != Some(b.tenant)
        || text(task, "workspace_id")? != Some(b.workspace)
        || text(run, "tenant_id")? != Some(b.tenant)
        || text(run, "task_id")? != Some(task_id.as_str())
        || text(metadata, "source")? != Some("forgejo-webhook")
        || text(metadata, "repo")? != Some(b.repository)
        || text(metadata, "native_workflow_receipt")? != Some(key)
        || text(metadata, "workflow_stage")? != Some(stage_name)
        || metadata.get("workflow_attempt") != Some(&u64::from(snapshot.state.attempt()).into())
        || text(task, "agent_type")? != Some(agent_type)
        || (matches!(stage, Stage::Code | Stage::Review)
            && text(metadata, "parent_task_id")? != Some(snapshot.state.parent_task()))
    {
        return Err(Error::Forbidden);
    }
    if stage == Stage::Fix
        && (text(metadata, "parent_task_id")? != Some(snapshot.state.review_task())
            || text(metadata, "review_task_id")? != Some(snapshot.state.review_task()))
    {
        return Err(Error::Forbidden);
    }
    let creation=one(&mut c,"SELECT to_jsonb(r) FROM forgejo_task_creation r WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3",&[Some(b.tenant),Some(b.repository),Some(key)])?.ok_or(Error::Conflict)?;
    if metadata.get("forgejo_agent_task_id") != creation.get("remote_task_id") {
        return Err(Error::Conflict);
    }
    if matches!(stage, Stage::Review | Stage::Fix) {
        if metadata.get("review_owner") == Some(&Value::Bool(true)) {
            return Err(Error::Conflict);
        }
        let saved=one(&mut c,"SELECT snapshot FROM forgejo_workflow_review_targets WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
        let pr = crate::forgejo::pull_request::PullRequest::from_snapshot(saved)
            .map_err(|_| Error::Conflict)?;
        if text(metadata, "pr_head_sha")? != Some(pr.head_sha.as_str())
            || text(metadata, "branch_name")? != Some(pr.branch.as_str())
            || metadata.get("pr_number") != Some(&pr.number.into())
        {
            return Err(Error::Conflict);
        }
    }
    let task_status = text(task, "status")?.ok_or(Error::Conflict)?;
    let mut status = match task_status {
        "completed" => Some(Status::Completed),
        "failed" => Some(Status::Failed),
        "cancelled" => Some(Status::Cancelled),
        "pending" | "queued" | "assigned" | "working" | "running" | "input-required"
        | "needs_input" => None,
        _ => return Err(Error::Conflict),
    };
    let mut cancelled_pending = false;
    if let Some(now) = cancel_at
        && cancelling
        && status.is_none()
        && matches!(task_status, "pending" | "queued")
        && text(run, "status")? == Some("queued")
        && text(run, "lease_owner")?.is_none()
        && text(run, "lease_expires_at")?.is_none()
    {
        let run_id = text(run, "id")?.ok_or(Error::Conflict)?;
        let active = rows(
            &mut c,
            "SELECT to_jsonb(r) FROM task_runs r WHERE task_id=$1 AND status IN ('queued','running','needs_input') ORDER BY id LIMIT 2 FOR UPDATE",
            &[Some(&task_id)],
        )?;
        if active.len() != 1 || text(&active[0], "id")? != Some(run_id) {
            return Err(Error::Conflict);
        }
        let date = now.isoformat();
        c.query("UPDATE task_runs SET status='cancelled',completed_at=$3::timestamptz,updated_at=$3::timestamptz,lease_owner=NULL,lease_expires_at=NULL WHERE id=$1 AND tenant_id=$2",&[Some(run_id),Some(b.tenant),Some(&date)]).map_err(|_|Error::Unavailable)?;
        c.query("UPDATE tasks SET status='cancelled',completed_at=COALESCE(completed_at,$3::timestamptz),updated_at=$3::timestamptz WHERE id=$1 AND tenant_id=$2",&[Some(&task_id),Some(b.tenant),Some(&date)]).map_err(|_|Error::Unavailable)?;
        super::decision_audit::settle_task(&mut c, b.tenant, &task_id)?;
        status = Some(Status::Cancelled);
        cancelled_pending = true;
    }
    let mut advanced = false;
    if let Some(status) = status {
        if !cancelled_pending && text(run, "status")? != Some(task_status) {
            return Err(Error::Conflict);
        }
        let event = if cancelling {
            Event::Cancelled
        } else {
            Event::Terminal {
                task: task_id,
                status,
                verdict: if stage == Stage::Review {
                    let result = text(task, "result")?.unwrap_or("");
                    if result.len() > 1024 * 1024 {
                        return Err(Error::Invalid);
                    }
                    match crate::forgejo::review::verdict(result) {
                        Some("APPROVED") => Verdict::Approved,
                        Some("CHANGES_REQUESTED") => Verdict::ChangesRequested,
                        Some("BLOCKED") => Verdict::Blocked,
                        _ => Verdict::Unknown,
                    }
                } else {
                    Verdict::Unknown
                },
                review_owner: false,
            }
        };
        snapshot = journal::advance_on(
            &mut c,
            b,
            key,
            Some(Delivery {
                id: &if matches!(stage, Stage::Review | Stage::Fix) {
                    format!(
                        "{stage_name}-terminal:{}:{}",
                        snapshot.state.attempt(),
                        snapshot.state.fix_round()
                    )
                } else {
                    format!("{stage_name}-terminal:{}", snapshot.state.attempt())
                },
                expected_revision: snapshot.revision,
                event: &event,
            }),
            &mut authorize,
        )?;
        advanced = true;
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Observed { snapshot, advanced })
}
