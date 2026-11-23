//! Consume signed review events and queue any retry in the same transaction.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    forgejo_review_snapshot::{self as snapshot, Scope},
    usage::Config,
};
use crate::json::{Object, Value};
pub fn consume(
    config: &Config,
    scope: &Scope<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<usize, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let owner = snapshot::owner(&mut c, scope)?;
    authorize(&owner)?;
    let number = scope.number.to_string();
    let args = [
        Some(scope.tenant),
        Some(scope.repository),
        Some(number.as_str()),
    ];
    let pending = rows(
        &mut c,
        "SELECT to_jsonb(r) FROM forgejo_review_inbox r WHERE tenant_id=$1 AND repository=$2 AND pr_number=$3::bigint AND EXISTS(SELECT 1 FROM forgejo_review_enrollments e WHERE e.tenant_id=r.tenant_id AND e.repository=r.repository AND e.pr_number=r.pr_number AND e.workspace_id=$4) AND consumed_at IS NULL ORDER BY created_at,payload_digest LIMIT 100 FOR UPDATE",
        &[args[0], args[1], args[2], text(&owner, "workspace_id")?],
    )?;
    let Some(Value::Object(meta)) = owner.get("metadata") else {
        return Err(Error::Invalid);
    };
    if pending
        .iter()
        .any(|r| text(r, "action").ok().flatten() == Some("retry"))
        && matches!(
            text(&owner, "status")?,
            Some("completed" | "failed" | "cancelled")
        )
        && text(meta, "review_verdict")? != Some("APPROVED")
        && super::forgejo_owner_retry::window_open(&mut c, scope)?
    {
        let attempt = match meta.get("review_attempt") {
            None => 1,
            Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        let epoch = attempt
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or(Error::Invalid)?;
        c.query("INSERT INTO forgejo_owner_retries(tenant_id,owner_task_id,requested_epoch) VALUES($1,$2,$3::bigint) ON CONFLICT(tenant_id,owner_task_id) DO UPDATE SET requested_epoch=GREATEST(forgejo_owner_retries.requested_epoch,EXCLUDED.requested_epoch),updated_at=NOW()",
            &[Some(scope.tenant),Some(scope.owner),Some(&epoch.to_string())]).map_err(|_|Error::Unavailable)?;
    }
    for receipt in &pending {
        one(&mut c,"WITH r AS (UPDATE forgejo_review_inbox SET consumed_at=NOW() WHERE tenant_id=$1 AND repository=$2 AND payload_digest=$3 AND consumed_at IS NULL RETURNING payload_digest) SELECT to_jsonb(r) FROM r",
            &[Some(scope.tenant),Some(scope.repository),text(receipt,"payload_digest")?])?.ok_or(Error::Conflict)?;
    }
    authorize(&owner)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(pending.len())
}
