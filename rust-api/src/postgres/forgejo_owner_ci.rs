//! Atomically deduplicate settled-CI retries and enqueue the retry signal.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    forgejo_review_snapshot::{self as snapshots, Scope},
    usage::Config,
};
use crate::{
    forgejo::{client::Client, publisher, retry_checks, review_evidence},
    json::{self, Object, Value},
};
fn candidate(
    c: &mut super::Session,
    scope: &Scope<'_>,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    let t = snapshots::owner(c, scope)?;
    authorize(&t)?;
    let Some(Value::Object(m)) = t.get("metadata") else {
        return Err(Error::Invalid);
    };
    if text(&t, "status")? != Some("failed") || text(m, "review_verdict")? != Some("BLOCKED") {
        return Ok(None);
    }
    if !super::forgejo_owner_retry::window_open(c, scope)? {
        return Ok(None);
    }
    if let Some(id) = text(m, "recovery_task_id")?
        && let Some(writer) = one(
            c,
            "SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND tenant_id=$2 FOR SHARE",
            &[Some(id), Some(scope.tenant)],
        )?
        && matches!(
            text(&writer, "status")?,
            Some("pending" | "queued" | "assigned" | "running" | "working" | "in_progress")
        )
    {
        return Ok(None);
    }
    Ok(Some(m.clone()))
}
fn read(
    config: &Config,
    scope: &Scope<'_>,
    authorize: &mut impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Object>, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let m = candidate(&mut c, scope, authorize)?;
    command(&mut c, "ROLLBACK", Transaction::Idle)?;
    Ok(m)
}
pub fn queue(
    config: &Config,
    scope: &Scope<'_>,
    client: &Client,
    required: &[String],
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<bool, Error> {
    if required.is_empty() {
        return Ok(false);
    }
    if required.len() > 128
        || required.iter().any(|name| {
            name.trim().is_empty() || name.len() > 1024 || name.chars().any(char::is_control)
        })
    {
        return Err(Error::Invalid);
    }
    if client.repository() != scope.repository {
        return Err(Error::Invalid);
    }
    let Some(original) = read(config, scope, &mut authorize)? else {
        return Ok(false);
    };
    let mut denied = None;
    let mut check = || {
        read(config, scope, &mut authorize)
            .and_then(|m| {
                if m.as_ref() != Some(&original) {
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
    let result = client
        .bound_review_head(scope.number, scope.head, &mut check)
        .and_then(|_| client.review_checks(scope.head, &mut check))
        .and_then(|checks| {
            client
                .bound_review_head(scope.number, scope.head, &mut check)
                .map(|_| checks)
        });
    if let Some(e) = denied {
        return Err(e);
    }
    let checks = result.map_err(|_| Error::Unavailable)?;
    let Some(states) = retry_checks::settled(required, &checks) else {
        return Ok(false);
    };
    if retry_checks::previously_seen(&states, &original) {
        return Ok(false);
    }
    let encoded = json::encode(&Value::Object(states));
    let signature = review_evidence::digest(encoded.as_bytes());
    let Some(Value::Number(n)) = original.get("review_attempt") else {
        return Err(Error::Invalid);
    };
    let next = n
        .as_str()
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_add(1))
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)?;
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    if candidate(&mut c, scope, &mut authorize)?.as_ref() != Some(&original) {
        return Err(Error::Conflict);
    }
    let inserted=one(&mut c,"WITH r AS (INSERT INTO forgejo_owner_ci_retries(tenant_id,owner_task_id,signature,states,requested_epoch) VALUES($1,$2,$3,$4::jsonb,$5::bigint) ON CONFLICT DO NOTHING RETURNING signature) SELECT to_jsonb(r) FROM r",
        &[Some(scope.tenant),Some(scope.owner),Some(&signature),Some(&encoded),Some(&next.to_string())])?.is_some();
    if inserted {
        c.query("INSERT INTO forgejo_owner_retries(tenant_id,owner_task_id,requested_epoch) VALUES($1,$2,$3::bigint) ON CONFLICT(tenant_id,owner_task_id) DO UPDATE SET requested_epoch=GREATEST(forgejo_owner_retries.requested_epoch,EXCLUDED.requested_epoch),updated_at=NOW()",
            &[Some(scope.tenant),Some(scope.owner),Some(&next.to_string())]).map_err(|_|Error::Unavailable)?;
        c.query("UPDATE tasks SET metadata=metadata || jsonb_build_object('review_checks_retry',$3::text),updated_at=NOW() WHERE tenant_id=$1 AND id=$2",
            &[Some(scope.tenant),Some(scope.owner),Some(&encoded)]).map_err(|_|Error::Unavailable)?;
    }
    // Authorization can be revoked after the network reads or either insert.
    let owner = snapshots::owner(&mut c, scope)?;
    authorize(&owner)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(inserted)
}
