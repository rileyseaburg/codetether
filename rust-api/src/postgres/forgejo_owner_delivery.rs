//! Publish the frozen owner decision, preserving ambiguous writes for reconciliation.
//! A review receipt alone does not mark the owner complete: commit status is separate.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::{
    forgejo::{
        client::Client,
        publisher,
        pull_reviews::{Posted, PullReview},
    },
    json::{Object, Value},
};

fn remote(e: publisher::Error) -> Error {
    match e {
        publisher::Error::Invalid => Error::Invalid,
        publisher::Error::Unavailable => Error::Unavailable,
        publisher::Error::OutcomeUnknown => Error::OutcomeUnknown,
    }
}
fn locked(
    c: &mut super::Session,
    scope: &Scope<'_>,
    attempt: u64,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Object, Error> {
    let owner = snapshots::owner(c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if attempt == 0
        || text(&owner, "status")? != Some("working")
        || meta.get("review_attempt") != Some(&attempt.into())
    {
        return Err(Error::Conflict);
    }
    if meta.get("review_owner_cancel_requested_attempt") == Some(&attempt.into())
        || meta.get("review_chunks_cancel_pending_attempt") == Some(&attempt.into())
    {
        return Err(Error::Conflict);
    }
    let row=one(c,"SELECT to_jsonb(d) FROM forgejo_review_decisions d WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint FOR UPDATE",
        &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string())])?.ok_or(Error::Conflict)?;
    if text(&row, "state")? != Some("pending")
        || text(&row, "repository")? != Some(scope.repository)
        || text(&row, "head_sha")? != Some(scope.head)
        || row.get("pr_number") != Some(&scope.number.into())
    {
        return Err(Error::Conflict);
    }
    Ok(row)
}
fn render(scope: &Scope<'_>, attempt: u64, row: &Object) -> Result<PullReview, Error> {
    let Some(Value::Object(d)) = row.get("decision") else {
        return Err(Error::Invalid);
    };
    PullReview::owner(
        scope.owner,
        attempt,
        scope.head,
        text(d, "verdict")?.ok_or(Error::Invalid)?,
        text(d, "detail")?.ok_or(Error::Invalid)?,
    )
    .map_err(remote)
}
pub fn deliver(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    client: &Client,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    if client.repository() != scope.repository {
        return Err(Error::Invalid);
    }
    let gateway = client.address().to_string();
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let original = locked(&mut c, scope, attempt, &mut authorize)?;
    let review = render(scope, attempt, &original)?;
    let fresh = matches!(original.get("review_state"), None | Some(Value::Null));
    if !fresh && text(&original, "review_gateway")? != Some(gateway.as_str()) {
        return Err(Error::Conflict);
    }
    if let Some(Value::Number(id)) = original.get("review_id") {
        let id = id.as_str().parse().map_err(|_| Error::Invalid)?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        return Ok(id);
    }
    if fresh {
        c.query("UPDATE forgejo_review_decisions SET review_state='posting',review_gateway=$4 WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint",
            &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string()),Some(&gateway)]).map_err(|_|Error::Unavailable)?;
    }
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;

    // Every remote read/write checks both current local authorization and current PR head.
    let mut denied = None;
    let mut local_check = || {
        let result = (|| {
            let mut c = config.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            let current = locked(&mut c, scope, attempt, &mut authorize)?;
            if current.get("decision") != original.get("decision")
                || text(&current, "review_gateway")? != Some(gateway.as_str())
            {
                return Err(Error::Conflict);
            }
            command(&mut c, "ROLLBACK", Transaction::Idle)
        })();
        result.map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    };
    let mut check = || {
        client
            .bound_review_head(scope.number, scope.head, &mut local_check)
            .map(|_| ())
    };
    let result = client
        .find_pull_review(scope.number, &review, &mut check)
        .and_then(|found| match found {
            Some(id) => Ok(Posted::Review(id)),
            None if fresh => client.create_pull_review(scope.number, &review, &mut check),
            None => Err(publisher::Error::OutcomeUnknown),
        });
    if let Some(e) = denied {
        return Err(e);
    }
    let Posted::Review(id) = result.map_err(remote)? else {
        return Err(Error::OutcomeUnknown);
    };
    if id == 0 || id > i64::MAX as u64 {
        return Err(Error::OutcomeUnknown);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let current = locked(&mut c, scope, attempt, &mut authorize)?;
    if current.get("decision") != original.get("decision")
        || text(&current, "review_gateway")? != Some(gateway.as_str())
    {
        return Err(Error::Conflict);
    }
    one(&mut c,"WITH d AS (UPDATE forgejo_review_decisions SET review_state='delivered',review_id=$4::bigint WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND (review_id IS NULL OR review_id=$4::bigint) RETURNING owner_task_id) SELECT to_jsonb(d) FROM d",
        &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string()),Some(&id.to_string())])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(id)
}
