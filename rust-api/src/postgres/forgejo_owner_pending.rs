//! Durable pending and cancellation checks bound to one review attempt.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::{
    forgejo::{client::Client, commit_status::CommitStatus, publisher},
    json::{Object, Value},
};
#[derive(Clone, Copy)]
enum Phase {
    Pending,
    Cancelled,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Cancelled => "cancelled",
        }
    }
}
fn remote(e: publisher::Error) -> Error {
    match e {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}
fn owner(
    c: &mut super::Session,
    scope: &Scope<'_>,
    attempt: u64,
    phase: Phase,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let t = snapshots::owner(c, scope)?;
    authorize(&t)?;
    let Some(Value::Object(m)) = t.get("metadata") else {
        return Err(Error::Invalid);
    };
    let cancelled = matches!(phase, Phase::Cancelled);
    if attempt == 0
        || text(&t, "status")? != Some(if cancelled { "cancelled" } else { "working" })
        || m.get("review_attempt") != Some(&attempt.into())
        || (m.get("review_chunks_cancelled_attempt") == Some(&attempt.into())) != cancelled
    {
        return Err(Error::Conflict);
    }
    if let Some(decision) = one(
        c,
        "SELECT jsonb_build_object('state',state) FROM forgejo_review_decisions WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint",
        &[
            Some(scope.tenant),
            Some(scope.owner),
            Some(&attempt.to_string()),
        ],
    )? && (!cancelled || text(&decision, "state")? != Some("cancelled"))
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
fn current(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    phase: Phase,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    owner(&mut c, scope, attempt, phase, authorize)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)
}
fn publish_phase(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    phase: Phase,
    client: &Client,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    if client.repository() != scope.repository {
        return Err(Error::Invalid);
    }
    let mut denied = None;
    let pr = client.bound_review_head(scope.number, scope.head, || {
        current(config, scope, attempt, phase, &mut authorize).map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    });
    if let Some(e) = denied {
        return Err(e);
    }
    let (pr, _) = pr.map_err(remote)?;
    let (state, description) = match phase {
        Phase::Pending => ("pending", "Complete diff review in progress"),
        Phase::Cancelled => ("error", "Review cancelled; no approval issued"),
    };
    let status = CommitStatus::new(state, description, &pr.url).map_err(remote)?;
    let gateway = client.address().to_string();
    let args = [Some(scope.tenant), Some(scope.owner)];
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    owner(&mut c, scope, attempt, phase, &mut authorize)?;
    let old = one(
        &mut c,
        "SELECT to_jsonb(p) FROM forgejo_owner_pending p WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND phase=$4 FOR UPDATE",
        &[
            args[0],
            args[1],
            Some(&attempt.to_string()),
            Some(phase.name()),
        ],
    )?;
    let fresh = old.is_none();
    if let Some(old) = old {
        if text(&old, "repository")? != Some(scope.repository)
            || text(&old, "head_sha")? != Some(scope.head)
            || old.get("pr_number") != Some(&scope.number.into())
            || text(&old, "gateway")? != Some(gateway.as_str())
            || text(&old, "target_url")? != Some(pr.url.as_str())
        {
            return Err(Error::Conflict);
        }
        if let Some(Value::Number(id)) = old.get("status_id") {
            let id = id.as_str().parse().map_err(|_| Error::Invalid)?;
            command(&mut c, "ROLLBACK", Transaction::Idle)?;
            return Ok(id);
        }
    } else {
        c.query("INSERT INTO forgejo_owner_pending(tenant_id,owner_task_id,attempt,repository,pr_number,head_sha,gateway,target_url,state,phase) VALUES($1,$2,$3::bigint,$4,$5::bigint,$6,$7,$8,'posting',$9)",
            &[args[0],args[1],Some(&attempt.to_string()),Some(scope.repository),Some(&scope.number.to_string()),Some(scope.head),Some(&gateway),Some(&pr.url),Some(phase.name())]).map_err(|_|Error::Unavailable)?;
    }
    owner(&mut c, scope, attempt, phase, &mut authorize)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let mut denied = None;
    let mut check = || {
        let (live, _) = client.bound_review_head(scope.number, scope.head, || {
            current(config, scope, attempt, phase, &mut authorize).map_err(|e| {
                denied = Some(e);
                publisher::Error::Unavailable
            })
        })?;
        if live.url != pr.url {
            return Err(publisher::Error::Invalid);
        }
        Ok(())
    };
    let result = client
        .find_commit_status(scope.head, &status, &mut check)
        .and_then(|id| match id {
            Some(id) => Ok(id),
            None if fresh => client.create_commit_status(scope.head, &status, &mut check),
            None => Err(publisher::Error::OutcomeUnknown),
        });
    if let Some(e) = denied {
        return Err(e);
    }
    let id = result.map_err(remote)?;
    if id == 0 || id > i64::MAX as u64 {
        return Err(Error::OutcomeUnknown);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    owner(&mut c, scope, attempt, phase, &mut authorize)?;
    one(&mut c,"WITH p AS (UPDATE forgejo_owner_pending SET state='delivered',status_id=$4::bigint WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND phase=$5 AND (status_id IS NULL OR status_id=$4::bigint) RETURNING owner_task_id) SELECT to_jsonb(p) FROM p",
        &[args[0],args[1],Some(&attempt.to_string()),Some(&id.to_string()),Some(phase.name())])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(id)
}

/// Publish the pending check before admitting chunks.
pub fn publish(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    client: &Client,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    publish_phase(config, scope, attempt, Phase::Pending, client, authorize)
}
/// Publish cancellation only after the owner and its active runs are cancelled.
pub fn publish_cancelled(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    client: &Client,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    publish_phase(config, scope, attempt, Phase::Cancelled, client, authorize)
}
