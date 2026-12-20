//! Complete an owner only after both review and commit-status receipts exist.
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
fn load(
    c: &mut super::Session,
    scope: &Scope<'_>,
    attempt: u64,
    client: &Client,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Object, Error> {
    let owner = snapshots::owner(c, scope)?;
    authorize(&owner)?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if attempt == 0 || meta.get("review_attempt") != Some(&attempt.into()) {
        return Err(Error::Conflict);
    }
    if meta.get("review_owner_cancel_requested_attempt") == Some(&attempt.into())
        || meta.get("review_chunks_cancel_pending_attempt") == Some(&attempt.into())
    {
        return Err(Error::Conflict);
    }
    let row=one(c,"SELECT to_jsonb(d) FROM forgejo_review_decisions d WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint FOR UPDATE",
        &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string())])?.ok_or(Error::Conflict)?;
    if text(&row, "repository")? != Some(scope.repository)
        || text(&row, "head_sha")? != Some(scope.head)
        || row.get("pr_number") != Some(&scope.number.into())
        || text(&row, "review_state")? != Some("delivered")
        || text(&row, "review_gateway")? != Some(client.address().to_string().as_str())
    {
        return Err(Error::Conflict);
    }
    match (text(&row, "state")?, text(&owner, "status")?) {
        (Some("pending"), Some("working")) => (),
        (Some("published"), Some("completed" | "failed"))
            if text(&row, "status_state")? == Some("delivered") => {}
        _ => return Err(Error::Conflict),
    }
    Ok(row)
}
fn read(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    client: &Client,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Object, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row = load(&mut c, scope, attempt, client, authorize)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(row)
}
pub fn finish(
    config: &Config,
    scope: &Scope<'_>,
    attempt: u64,
    client: &Client,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<u64, Error> {
    if client.repository() != scope.repository {
        return Err(Error::Invalid);
    }
    let original = read(config, scope, attempt, client, &mut authorize)?;
    if text(&original, "state")? == Some("published") {
        return match original.get("status_id") {
            Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid),
            _ => Err(Error::Conflict),
        };
    }
    let Some(Value::Object(decision)) = original.get("decision") else {
        return Err(Error::Invalid);
    };
    let verdict = text(decision, "verdict")?.ok_or(Error::Invalid)?;
    if !matches!(verdict, "APPROVED" | "CHANGES_REQUESTED" | "BLOCKED") {
        return Err(Error::Invalid);
    }
    let result = format!(
        "{verdict}\n\n{}",
        text(decision, "detail")?.ok_or(Error::Invalid)?
    );
    let mut denied = None;
    let mut check_local = || {
        read(config, scope, attempt, client, &mut authorize)
            .and_then(|row| {
                if row.get("decision") != original.get("decision") {
                    Err(Error::Conflict)
                } else {
                    Ok(())
                }
            })
            .map_err(|e| {
                denied = Some(e);
                publisher::Error::Unavailable
            })
    };
    let pr = client.bound_review_head(scope.number, scope.head, &mut check_local);
    if let Some(e) = denied {
        return Err(e);
    }
    let (pr, _) = pr.map_err(remote)?;
    let status = CommitStatus::new(
        if verdict == "APPROVED" {
            "success"
        } else {
            "failure"
        },
        &format!("Harvester review: {}", verdict.to_ascii_lowercase()),
        &pr.url,
    )
    .map_err(remote)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row = load(&mut c, scope, attempt, client, &mut authorize)?;
    if row.get("decision") != original.get("decision") {
        return Err(Error::Conflict);
    }
    let fresh = matches!(row.get("status_state"), None | Some(Value::Null));
    if fresh {
        c.query("UPDATE forgejo_review_decisions SET status_state='posting',status_target_url=$4 WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint",
            &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string()),Some(&pr.url)]).map_err(|_|Error::Unavailable)?;
    } else if text(&row, "status_target_url")? != Some(pr.url.as_str()) {
        return Err(Error::Conflict);
    }
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    let mut denied = None;
    let mut check = || {
        let mut local = || {
            read(config, scope, attempt, client, &mut authorize)
                .and_then(|row| {
                    if row.get("decision") != original.get("decision")
                        || text(&row, "status_target_url")? != Some(pr.url.as_str())
                    {
                        Err(Error::Conflict)
                    } else {
                        Ok(())
                    }
                })
                .map_err(|e| {
                    denied = Some(e);
                    publisher::Error::Unavailable
                })
        };
        let (current, _) = client.bound_review_head(scope.number, scope.head, &mut local)?;
        if current.url != pr.url {
            return Err(publisher::Error::Invalid);
        }
        Ok(())
    };
    let outcome = client
        .find_commit_status(scope.head, &status, &mut check)
        .and_then(|id| match id {
            Some(id) => Ok(id),
            None if fresh => client.create_commit_status(scope.head, &status, &mut check),
            None => Err(publisher::Error::OutcomeUnknown),
        });
    if let Some(e) = denied {
        return Err(e);
    }
    let id = outcome.map_err(remote)?;
    if id == 0 || id > i64::MAX as u64 {
        return Err(Error::OutcomeUnknown);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row = load(&mut c, scope, attempt, client, &mut authorize)?;
    if row.get("decision") != original.get("decision")
        || text(&row, "status_target_url")? != Some(pr.url.as_str())
    {
        return Err(Error::Conflict);
    }
    one(&mut c,"WITH d AS (UPDATE forgejo_review_decisions SET state='published',status_state='delivered',status_id=$4::bigint WHERE tenant_id=$1 AND owner_task_id=$2 AND attempt=$3::bigint AND (status_id IS NULL OR status_id=$4::bigint) RETURNING owner_task_id) SELECT to_jsonb(d) FROM d",
        &[Some(scope.tenant),Some(scope.owner),Some(&attempt.to_string()),Some(&id.to_string())])?.ok_or(Error::Conflict)?;
    c.query("UPDATE tasks SET status=$3,result=$4,error=$5,completed_at=COALESCE(completed_at,NOW()),metadata=metadata || jsonb_build_object('review_verdict',$6::text,'review_published',true),updated_at=NOW() WHERE tenant_id=$1 AND id=$2",
        &[Some(scope.tenant),Some(scope.owner),Some(if verdict=="BLOCKED" {"failed"}else{"completed"}),Some(&result),if verdict=="BLOCKED" {Some("review_blocked")}else{None},Some(verdict)]).map_err(|_|Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(id)
}
