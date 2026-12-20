//! Recover stale ticket claims; the caller owns the tenant transaction.
//! Example: `use codetether_api::postgres::board_reaper::reaper::reclaim_expired_leases;`
use super::{destination, integer, system_actor, text};
use crate::{boards::WorkflowCategory, json::{Object, Value},
    postgres::{Session, execution_claim::{Error, one, rows}, tickets::comments_repo::record_event}};

/// Retry claims below the maximum; block exhausted claims.
/// ```
/// use codetether_api::{boards::WorkflowCategory, postgres::board_reaper::reaper::expired_lease_target};
/// assert_eq!(expired_lease_target(1, 5), (WorkflowCategory::Ready, None));
/// ```
pub fn expired_lease_target(claim_attempts: i64, max_claim_attempts: i64) -> (WorkflowCategory, Option<&'static str>) {
    if claim_attempts >= max_claim_attempts {
        (WorkflowCategory::Blocked, Some("max_attempts_exceeded"))
    } else { (WorkflowCategory::Ready, None) }
}

/// Reclaim 1..=100 expired claims atomically with their links and audit events.
/// Requires a tenant transaction; the caller must roll back any error.
/// ```no_run
/// # use codetether_api::postgres::{Session, board_reaper::reaper::reclaim_expired_leases};
/// # fn example(c: &mut Session) {
/// let reclaimed = reclaim_expired_leases(c, "tenant-1", 25);
/// # }
/// ```
pub fn reclaim_expired_leases(c: &mut Session, tenant_id: &str, limit: u32) -> Result<Vec<Object>, Error> {
    let limit = limit.clamp(1, 100).to_string();
    let locked = rows(c, "SELECT to_jsonb(t)||jsonb_build_object('max_claim_attempts',b.max_claim_attempts) \
        FROM tickets t JOIN boards b ON b.id=t.board_id AND b.tenant_id=t.tenant_id \
        WHERE t.tenant_id=$1 AND t.claim_lease_expires_at IS NOT NULL \
        AND t.claim_lease_expires_at<=NOW() ORDER BY t.claim_lease_expires_at,t.id \
        LIMIT $2::integer FOR UPDATE OF t SKIP LOCKED", &[Some(tenant_id), Some(&limit)])?;
    let actor = system_actor(tenant_id);
    let mut reclaimed = Vec::new();
    for ticket in locked {
        let id = text(&ticket, "id")?;
        let board = text(&ticket, "board_id")?;
        let epoch = integer(&ticket, "claim_epoch")?;
        let epoch_param = epoch.to_string();
        let (category, reason) = expired_lease_target(integer(&ticket, "claim_attempts")?,
            integer(&ticket, "max_claim_attempts")?);
        let column = destination(c, tenant_id, board, category)?;
        let updated = one(c, "WITH changed AS (UPDATE tickets t SET column_id=$3::uuid, \
            blocked_reason=$4,claimed_by_worker_id=NULL,claimed_by_agent_id=NULL, \
            claim_lease_expires_at=NULL,active_task_id=NULL,version=t.version+1, \
            completed_at=NULL,updated_at=NOW() WHERE t.tenant_id=$1 AND t.id=$2::uuid \
            AND t.claim_epoch=$5::bigint AND t.claim_lease_expires_at<=NOW() RETURNING t.*), \
            expired AS (UPDATE ticket_task_links l SET status='expired',completed_at=NOW() \
            FROM changed t WHERE l.tenant_id=t.tenant_id AND l.ticket_id=t.id \
            AND l.claim_epoch=t.claim_epoch AND l.status='running' RETURNING l.id) \
            SELECT to_jsonb(changed) FROM changed",
            &[Some(tenant_id), Some(id), Some(&column), reason, Some(&epoch_param)])?
            .ok_or(Error::Conflict)?;
        let dedupe = format!("lease_expired:{id}:{epoch}");
        record_event(c, &actor, board, id, "ticket.lease_expired", Some(epoch),
            Some(&dedupe), &Value::Object(updated.clone()))?;
        reclaimed.push(updated);
    }
    Ok(reclaimed)
}