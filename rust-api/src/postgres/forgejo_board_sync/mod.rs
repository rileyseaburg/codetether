//! Transactional webhook sync; callers authorize, set tenant RLS, and commit or roll back.
//! Callers use READ COMMITTED so the post-lock dedupe read sees committed deliveries.
//! Examples assume the separately owned PostgreSQL module registration.
//! Example: `use codetether_api::postgres::forgejo_board_sync::webhook_actor;`
/// PR snapshots. Example: `use codetether_api::postgres::forgejo_board_sync::apply_pr;`
pub mod apply_pr;
/// Reviews and CI. Example: `use codetether_api::postgres::forgejo_board_sync::apply_review;`
pub mod apply_review;
/// Commands. Example: `use codetether_api::postgres::forgejo_board_sync::apply_command;`
pub mod apply_command;
/// Signed webhook projection bridge; example: `forgejo_board_sync::webhook_bridge::project_signed_webhook`.
pub mod webhook_bridge;
#[cfg(test)]
mod tests;
use crate::{boards::WorkflowCategory, json::{Object, Value}, postgres::{Session,
    boards::auth::Actor, execution_claim::{Error, one}, tickets::comments_repo::record_event}};

/// Construct the dedicated, tenant-scoped webhook identity.
/// ```
/// let a = codetether_api::postgres::forgejo_board_sync::webhook_actor("tenant-1");
/// assert_eq!((a.user_id.as_str(), a.actor_type), ("forgejo-webhook", "forgejo_webhook"));
/// ```
pub fn webhook_actor(tenant_id: &str) -> Actor {
    Actor { tenant_id: tenant_id.into(), user_id: "forgejo-webhook".into(), actor_type: "forgejo_webhook" }
}
/// Terminal PR states override the draft flag; unknown non-drafts do not move.
/// ```
/// use codetether_api::{boards::WorkflowCategory, postgres::forgejo_board_sync::target_category_for_pr};
/// assert_eq!(target_category_for_pr("merged", true), Some(WorkflowCategory::Done));
/// ```
pub fn target_category_for_pr(remote_state: &str, is_draft: bool) -> Option<WorkflowCategory> {
    match remote_state {
        "merged" => Some(WorkflowCategory::Done),
        "closed" => Some(WorkflowCategory::Ready),
        "draft" => Some(WorkflowCategory::InProgress),
        _ if is_draft => Some(WorkflowCategory::InProgress),
        "open" => Some(WorkflowCategory::InReview),
        _ => None,
    }
}
/// Move to the first matching column; a missing destination is an error, not success.
/// Within this module: `move_to_category(c, "tenant", id, WorkflowCategory::Done, true)?`.
pub(super) fn move_to_category(c: &mut Session, tenant: &str, ticket_id: &str, cat: WorkflowCategory, clear_claim: bool) -> Result<Option<Object>, Error> {
    let Some(ticket) = one(c, "SELECT to_jsonb(t) FROM tickets t WHERE tenant_id=$1 AND id=$2::uuid FOR UPDATE", &[Some(tenant), Some(ticket_id)])? else { return Ok(None) };
    let board = text(&ticket, "board_id")?;
    let dest = one(c, "SELECT jsonb_build_object('id',id) FROM board_columns WHERE tenant_id=$1 AND board_id=$2::uuid AND category=$3 ORDER BY position,id LIMIT 1 FOR SHARE", &[Some(tenant), Some(board), Some(cat.as_str())])?.ok_or(Error::Invalid)?;
    let column = text(&dest, "id")?;
    one(c, "WITH changed AS (UPDATE tickets SET column_id=$3::uuid,version=version+1,updated_at=NOW(), \
        completed_at=CASE WHEN $4::text='done' THEN NOW() ELSE NULL END, \
        claimed_by_worker_id=CASE WHEN $5::boolean THEN NULL ELSE claimed_by_worker_id END, \
        claimed_by_agent_id=CASE WHEN $5::boolean THEN NULL ELSE claimed_by_agent_id END, \
        claim_role=CASE WHEN $5::boolean THEN NULL ELSE claim_role END, \
        claim_lease_expires_at=CASE WHEN $5::boolean THEN NULL ELSE claim_lease_expires_at END, \
        active_task_id=CASE WHEN $5::boolean THEN NULL ELSE active_task_id END \
        WHERE tenant_id=$1 AND id=$2::uuid AND board_id=$6::uuid RETURNING *) \
        SELECT to_jsonb(changed) FROM changed", &[Some(tenant), Some(ticket_id), Some(column),
        Some(cat.as_str()), Some(if clear_claim { "true" } else { "false" }), Some(board)])
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) { Some(Value::String(s)) => Ok(s), _ => Err(Error::Unavailable) }
}
// Lock before a separate dedupe read: concurrent retries cannot repeat side effects.
fn pending(c: &mut Session, tenant: &str, id: &str, key: &str) -> Result<Option<Object>, Error> {
    let ticket = one(c, "SELECT to_jsonb(t) FROM tickets t WHERE tenant_id=$1 AND id=$2::uuid FOR UPDATE", &[Some(tenant), Some(id)])?;
    if ticket.is_none() { return Ok(None); }
    if one(c, "SELECT jsonb_build_object('seen',true) FROM ticket_events WHERE tenant_id=$1 AND ticket_id=$2::uuid AND dedupe_key=$3", &[Some(tenant), Some(id), Some(key)])?.is_some() { return Ok(None); }
    Ok(ticket)
}
fn emit(c: &mut Session, actor: &Actor, ticket: &Object, event: &str, key: &str) -> Result<(), Error> {
    record_event(c, actor, text(ticket, "board_id")?, text(ticket, "id")?, event,
        None, Some(key), &Value::Object(ticket.clone()))
}