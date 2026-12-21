//! Fence terminal task notifications against newer ticket claims.
//! Example: `use codetether_api::postgres::board_reaper::task_sync::sync_terminal_task;`
use super::{destination, integer, reaper::expired_lease_target, system_actor, text};
use crate::{boards::WorkflowCategory, json::{Object, Value}, postgres::{Session,
    execution_claim::{Error, one, rows}, tickets::comments_repo::record_event}};

/// Recognize only the four terminal task status spellings.
/// ```
/// use codetether_api::postgres::board_reaper::task_sync::is_terminal_task_status;
/// assert!(is_terminal_task_status("completed"));
/// assert!(!is_terminal_task_status("running"));
/// ```
pub fn is_terminal_task_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "rejected")
}

/// Synchronize matching links; return the first updated link, or None if absent.
/// Only the current task and epoch release a claim. Caller commits or rolls back.
/// ```no_run
/// # use codetether_api::postgres::{Session, board_reaper::task_sync::sync_terminal_task};
/// # fn example(c: &mut Session) {
/// let link = sync_terminal_task(c, "tenant-1", "task-1", "completed", Some("Done"));
/// # }
/// ```
pub fn sync_terminal_task(c: &mut Session, tenant_id: &str, task_id: &str, status: &str, summary: Option<&str>) -> Result<Option<Object>, Error> {
    if !is_terminal_task_status(status) { return Err(Error::Invalid); }
    let tickets = rows(c, "SELECT to_jsonb(t)||jsonb_build_object('link_id',l.id, \
        'link_epoch',l.claim_epoch,'max_claim_attempts',b.max_claim_attempts) \
        FROM tickets t JOIN ticket_task_links l ON l.tenant_id=t.tenant_id AND l.ticket_id=t.id \
        JOIN boards b ON b.tenant_id=t.tenant_id AND b.id=t.board_id \
        WHERE t.tenant_id=$1 AND l.task_id=$2 ORDER BY t.id FOR UPDATE OF t,l",
        &[Some(tenant_id), Some(task_id)])?;
    let actor = system_actor(tenant_id);
    let mut result = None;
    for ticket in tickets {
        let id = text(&ticket, "id")?;
        let board = text(&ticket, "board_id")?;
        let epoch = integer(&ticket, "link_epoch")?;
        let epoch_param = epoch.to_string();
        let link = one(c, "WITH changed AS (UPDATE ticket_task_links SET status=$3,summary=$4, \
            completed_at=NOW() WHERE tenant_id=$1 AND id=$2::uuid RETURNING *) \
            SELECT to_jsonb(changed) FROM changed",
            &[Some(tenant_id), Some(text(&ticket, "link_id")?), Some(status), summary])?
            .ok_or(Error::Conflict)?;
        if ticket.get("active_task_id").and_then(|v| match v { Value::String(s) => Some(s.as_str()), _ => None }) == Some(task_id)
            && integer(&ticket, "claim_epoch")? == epoch {
            let (column, reason) = if status == "completed" {
                let column = destination(c, tenant_id, board, WorkflowCategory::InReview)
                    .or_else(|_| destination(c, tenant_id, board, WorkflowCategory::Done))?;
                (Some(column), None)
            } else if matches!(status, "failed" | "cancelled") {
                let (category, reason) = expired_lease_target(integer(&ticket, "claim_attempts")?,
                    integer(&ticket, "max_claim_attempts")?);
                (Some(destination(c, tenant_id, board, category)?), reason)
            } else { (None, None) };
            one(c, "WITH changed AS (UPDATE tickets t SET active_task_id=NULL, \
                claimed_by_worker_id=NULL,claimed_by_agent_id=NULL,claim_lease_expires_at=NULL, \
                column_id=COALESCE($5::uuid,t.column_id), \
                blocked_reason=CASE WHEN $5::uuid IS NULL THEN t.blocked_reason ELSE $6 END, \
                completed_at=CASE WHEN $5::uuid IS NULL THEN t.completed_at ELSE NULL END, \
                version=t.version+1,updated_at=NOW() WHERE t.tenant_id=$1 AND t.id=$2::uuid \
                AND t.active_task_id=$3 AND t.claim_epoch=$4::bigint RETURNING t.id) \
                SELECT to_jsonb(changed) FROM changed",
                &[Some(tenant_id), Some(id), Some(task_id), Some(&epoch_param), column.as_deref(), reason])?
                .ok_or(Error::Conflict)?;
            let dedupe = format!("task_terminal:{id}:{task_id}:{epoch}");
            record_event(c, &actor, board, id, "ticket.task_terminal", Some(epoch),
                Some(&dedupe), &Value::Object(link.clone()))?;
            if status == "completed"
                && let Some(summary) = summary.filter(|value| !value.is_empty())
            {
                let body: String = summary.chars().take(8000).collect();
                one(c, "WITH inserted AS (INSERT INTO ticket_comments (tenant_id,ticket_id,author_type,author_id,comment_kind,body) VALUES ($1,$2::uuid,'system','runtime','handoff',$3) RETURNING *) SELECT to_jsonb(inserted) FROM inserted", &[Some(tenant_id), Some(id), Some(&body)])?.ok_or(Error::Unavailable)?;
            }
        }
        result.get_or_insert(link);
    }
    Ok(result)
}