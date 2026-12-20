//! Release dependency-blocked tickets in the caller's tenant transaction.
//! Example: `use codetether_api::postgres::board_reaper::unblocker::unblock_dependents;`
use super::{destination, text};
use crate::{boards::WorkflowCategory, json::{Object, Value}, postgres::{Session,
    boards::auth::Actor, execution_claim::{Error, one, rows}, tickets::comments_repo::record_event}};

/// Move eligible downstream tickets to their board's first ready column.
/// Manual blockers and unfinished dependency sources are never bypassed.
/// ```no_run
/// # use codetether_api::postgres::{Session, boards::auth::Actor, board_reaper::unblocker::unblock_dependents};
/// # fn example(c: &mut Session, actor: &Actor) {
/// let tickets = unblock_dependents(c, actor, "00000000-0000-0000-0000-000000000001");
/// # }
/// ```
pub fn unblock_dependents(c: &mut Session, actor: &Actor, completed_ticket_id: &str) -> Result<Vec<Object>, Error> {
    let candidates = rows(c, "SELECT jsonb_build_object('id',t.id,'board_id',t.board_id,'ticket_key',t.ticket_key) \
        FROM tickets t JOIN board_columns col ON col.tenant_id=t.tenant_id \
        AND col.board_id=t.board_id AND col.id=t.column_id \
        WHERE t.tenant_id=$1 AND col.category='blocked' AND t.blocked_reason IS NULL \
        AND EXISTS (SELECT 1 FROM ticket_dependencies d WHERE d.tenant_id=t.tenant_id \
            AND d.source_ticket_id=$2::uuid AND d.target_ticket_id=t.id AND d.relation_type='blocks') \
        AND NOT EXISTS (SELECT 1 FROM ticket_dependencies d \
            JOIN tickets src ON src.tenant_id=d.tenant_id AND src.id=d.source_ticket_id \
            JOIN board_columns sc ON sc.tenant_id=src.tenant_id AND sc.board_id=src.board_id AND sc.id=src.column_id \
            WHERE d.tenant_id=t.tenant_id AND d.target_ticket_id=t.id AND d.relation_type='blocks' \
            AND sc.category NOT IN ('done','cancelled')) \
        ORDER BY t.id FOR UPDATE OF t SKIP LOCKED", &[Some(&actor.tenant_id), Some(completed_ticket_id)])?;
    let mut unblocked = Vec::new();
    for ticket in candidates {
        let id = text(&ticket, "id")?;
        let board = text(&ticket, "board_id")?;
        let column = destination(c, &actor.tenant_id, board, WorkflowCategory::Ready)?;
        let updated = one(c, "WITH changed AS (UPDATE tickets SET column_id=$3::uuid, \
            version=version+1,updated_at=NOW(),completed_at=NULL \
            WHERE tenant_id=$1 AND id=$2::uuid AND blocked_reason IS NULL \
            RETURNING id,board_id,ticket_key) SELECT to_jsonb(changed) FROM changed",
            &[Some(&actor.tenant_id), Some(id), Some(&column)])?.ok_or(Error::Conflict)?;
        let dedupe = format!("unblocked:{id}:by:{completed_ticket_id}");
        record_event(c, actor, board, id, "ticket.unblocked", None, Some(&dedupe),
            &Value::Object(updated.clone()))?;
        unblocked.push(updated);
    }
    Ok(unblocked)
}