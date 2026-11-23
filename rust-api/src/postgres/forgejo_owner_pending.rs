//! Durable pending check, required before dispatching review chunks.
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
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let t = snapshots::owner(c, scope)?;
    authorize(&t)?;
    let Some(Value::Object(m)) = t.get("metadata") else {
        return Err(Error::Invalid);
    };
    if attempt == 0
        || text(&t, "status")? != Some("working")
        || m.get("review_attempt") != Some(&attempt.into())
        || m.get("review_chunks_cancelled_attempt") == Some(&attempt.into())
    {
        return Err(Error::Conflict);
    }
    if one(c,"SELECT jsonb_build_object('attempt',attempt) FROM forgejo_review_decisions WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint",
        &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string())])?.is_some() {return Err(Error::Conflict)}
    Ok(())
}
fn current(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    owner(&mut c, scope, attempt, authorize)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)
}
pub fn publish(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    client: &Client,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    if client.repository() != scope.repository {
        return Err(Error::Invalid);
    }
    let mut denied = None;
    let pr = client.bound_review_head(scope.number, scope.head, || {
        current(config, scope, attempt, &mut authorize).map_err(|e| {
            denied = Some(e);
            publisher::Error::Unavailable
        })
    });
    if let Some(e) = denied {
        return Err(e);
    }
    let (pr, _) = pr.map_err(remote)?;
    let status = CommitStatus::new("pending", "Complete diff review in progress", &pr.url)
        .map_err(remote)?;
    let gateway = client.address().to_string();
    let args = [Some(scope.tenant), Some(scope.owner)];
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    owner(&mut c, scope, attempt, &mut authorize)?;
    let old = one(
        &mut c,
        "SELECT to_jsonb(p) FROM forgejo_owner_pending p WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint FOR UPDATE",
        &[args[0], args[1], Some(&attempt.to_string())],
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
        c.query("INSERT INTO forgejo_owner_pending(tenant_id,owner_task_id,attempt,repository,pr_number,head_sha,gateway,target_url,state) VALUES($1,$2,$3::bigint,$4,$5::bigint,$6,$7,$8,'posting')",
            &[args[0],args[1],Some(&attempt.to_string()),Some(scope.repository),Some(&scope.number.to_string()),Some(scope.head),Some(&gateway),Some(&pr.url)]).map_err(|_|Error::Unavailable)?;
    }
    owner(&mut c, scope, attempt, &mut authorize)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let mut denied = None;
    let mut check = || {
        let (live, _) = client.bound_review_head(scope.number, scope.head, || {
            current(config, scope, attempt, &mut authorize).map_err(|e| {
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
    owner(&mut c, scope, attempt, &mut authorize)?;
    one(&mut c,"WITH p AS (UPDATE forgejo_owner_pending SET state='delivered',status_id=$4::bigint WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND (status_id IS NULL OR status_id=$4::bigint) RETURNING owner_task_id) SELECT to_jsonb(p) FROM p",
        &[args[0],args[1],Some(&attempt.to_string()),Some(&id.to_string())])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(id)
}
