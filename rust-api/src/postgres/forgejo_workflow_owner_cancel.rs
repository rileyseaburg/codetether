//! Cancel an attached owner's unclaimed work and advance its parent atomically.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_issue_inbox::Binding,
    forgejo_prepare_observation::Observed,
    forgejo_review_snapshot::Scope,
    forgejo_workflow_journal::{self as journal, Delivery},
    usage::Config,
};
use crate::{
    forgejo::{
        owner_identity::identities,
        pull_request::PullRequest,
        workflow::{Event, Phase, Stage},
    },
    json::{Object, Value},
    timestamp::Timestamp,
};
pub fn cancel(
    config: &Config,
    b: &Binding<'_>,
    key: &str,
    now: &Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
    mut authorize_owner: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Observed, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let mut snapshot = journal::advance_on(&mut c, b, key, None, &mut authorize)?;
    if !matches!(
        snapshot.state.phase(),
        Phase::Cancel {
            stage: Stage::Review,
            ..
        }
    ) {
        command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
        return Ok(Observed {
            snapshot,
            advanced: false,
        });
    }
    let link=one(&mut c,"SELECT to_jsonb(l) FROM forgejo_workflow_owner_reviews l WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
    let owner = text(&link, "owner_task_id")?.ok_or(Error::Conflict)?;
    if owner != snapshot.state.active_task() {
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
    let saved=one(&mut c,"SELECT snapshot FROM forgejo_workflow_review_targets WHERE tenant_id=$1 AND repository=$2 AND delivery_key=$3 AND parent_task_id=$4",&[Some(b.tenant),Some(b.repository),Some(key),Some(snapshot.state.parent_task())])?.ok_or(Error::Conflict)?;
    let pr = PullRequest::from_snapshot(saved).map_err(|_| Error::Conflict)?;
    let (id, _) = identities(b.repository, pr.number, &pr.head_sha).map_err(|_| Error::Conflict)?;
    if id != owner {
        return Err(Error::Conflict);
    }
    let attempt = match link.get("owner_attempt") {
        Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Conflict)?,
        _ => return Err(Error::Conflict),
    };
    let scope = Scope {
        tenant: b.tenant,
        owner,
        repository: b.repository,
        number: pr.number,
        head: &pr.head_sha,
    };
    super::forgejo_owner_cancel::cancel_unclaimed_on(&mut c, &scope, attempt, now, |task| {
        if text(task, "tenant_id")? != Some(b.tenant)
            || text(task, "workspace_id")? != Some(workspace_id)
        {
            return Err(Error::Forbidden);
        }
        authorize_owner(&workspace)
    })?;
    snapshot = journal::advance_on(
        &mut c,
        b,
        key,
        Some(Delivery {
            id: &format!(
                "owner-cancelled:{}:{}",
                snapshot.state.attempt(),
                snapshot.state.fix_round()
            ),
            expected_revision: snapshot.revision,
            event: &Event::Cancelled,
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
