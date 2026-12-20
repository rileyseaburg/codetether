//! Explicit Forgejo commands in the caller's tenant transaction; errors require rollback.
//! Example: `use codetether_api::postgres::forgejo_board_sync::apply_command::apply_slash_command;`
use super::{emit, move_to_category, pending, webhook_actor};
use crate::{boards::WorkflowCategory, forgejo::board_projection::SlashCommand, json::Object,
    postgres::{Session, execution_claim::{Error, one}, tickets::query_repo::resolve_ticket_id}};

/// Apply one command; missing/foreign tickets and already-applied deliveries return None.
/// Claim queues ready work; it does not impersonate a worker or acquire a lease.
/// ```no_run
/// # use codetether_api::{forgejo::board_projection::SlashCommand, postgres::{Session, forgejo_board_sync::apply_command::apply_slash_command}};
/// fn retry(c: &mut Session) { let _ = apply_slash_command(c, "tenant", "ENG-1", &SlashCommand::Retry, "command-1"); }
/// ```
pub fn apply_slash_command(c: &mut Session, tenant_id: &str, ticket_id_or_key: &str, cmd: &SlashCommand, dedupe_key: &str) -> Result<Option<Object>, Error> {
    let Some(id) = resolve_ticket_id(c, tenant_id, ticket_id_or_key)? else { return Ok(None) };
    if pending(c, tenant_id, &id, dedupe_key)?.is_none() { return Ok(None); }
    let actor = webhook_actor(tenant_id);
    let updated = match cmd {
        SlashCommand::SetPriority(p) => {
            let priority = p.value().to_string();
            one(c, "WITH changed AS (UPDATE tickets SET priority=$3::integer, \
                version=version+1,updated_at=NOW() WHERE tenant_id=$1 AND id=$2::uuid \
                RETURNING *) SELECT to_jsonb(changed) FROM changed",
                &[Some(tenant_id), Some(&id), Some(&priority)])?
        }
        SlashCommand::Block(_) | SlashCommand::Retry | SlashCommand::Claim => {
            let (category, reason) = if let SlashCommand::Block(reason) = cmd {
                (WorkflowCategory::Blocked, reason.as_deref())
            } else { (WorkflowCategory::Ready, None) };
            move_to_category(c, tenant_id, &id, category, true)?.ok_or(Error::Conflict)?;
            // The move already increments the version; this is the same logical update.
            one(c, "WITH changed AS (UPDATE tickets SET blocked_reason=$3,updated_at=NOW() \
                WHERE tenant_id=$1 AND id=$2::uuid RETURNING *) SELECT to_jsonb(changed) FROM changed",
                &[Some(tenant_id), Some(&id), reason])?
        }
    }.ok_or(Error::Conflict)?;
    emit(c, &actor, &updated, "ticket.forgejo_command", dedupe_key)?;
    Ok(Some(updated))
}