//! PR snapshots in the caller's transaction; errors require rollback.
//! Example: `use codetether_api::postgres::forgejo_board_sync::apply_pr::apply_pr_projection;`
use std::collections::BTreeSet;
use super::{emit, move_to_category, pending, target_category_for_pr, webhook_actor};
use crate::{forgejo::{board_correlation::TicketRef, board_projection::PrProjection},
    json::{Object, Value}, postgres::{Session, execution_claim::Error,
        tickets::query_repo::resolve_ticket_id, board_reaper::unblocker::unblock_dependents,
        ticket_forgejo::repo::{find_ticket_ids_for_pr, upsert_link}}};

/// Correlate, link, transition, audit, and release dependents once per delivery/ticket.
/// ```no_run
/// # use codetether_api::{forgejo::board_projection::PrProjection, postgres::{Session, forgejo_board_sync::apply_pr::apply_pr_projection}};
/// fn apply(c: &mut Session, p: &PrProjection) { let _ = apply_pr_projection(c, "tenant", p, "delivery-1"); }
/// ```
pub fn apply_pr_projection(c: &mut Session, tenant_id: &str, proj: &PrProjection, dedupe_key: &str) -> Result<Vec<Object>, Error> {
    let mut ids: BTreeSet<String> = find_ticket_ids_for_pr(c, tenant_id, &proj.repository, proj.pr_number)?.into_iter().collect();
    for reference in &proj.refs {
        let key = match reference {
            TicketRef::TicketKey(key) | TicketRef::TicketUuid(key) => key,
            TicketRef::IssueNumber(_) => continue,
        };
        if let Some(id) = resolve_ticket_id(c, tenant_id, key)? { ids.insert(id); }
    }
    let actor = webhook_actor(tenant_id);
    let mut result = Vec::new();
    for id in ids {
        let key = format!("fg_pr:{dedupe_key}:{id}");
        let Some(mut ticket) = pending(c, tenant_id, &id, &key)? else { continue };
        let mut body = Object::from([
            ("repository".into(), Value::String(proj.repository.clone())),
            ("link_type".into(), Value::String("pull_request".into())),
            ("external_number".into(), Value::from(proj.pr_number)),
            ("branch_name".into(), Value::String(proj.branch.clone())),
            ("head_sha".into(), Value::String(proj.head_sha.clone())),
            ("remote_state".into(), Value::String(proj.remote_state.into())),
            ("is_draft".into(), Value::Bool(proj.is_draft)),
        ]);
        if let Some(sha) = &proj.merge_commit_sha {
            body.insert("merge_commit_sha".into(), Value::String(sha.clone()));
        }
        upsert_link(c, &actor, &id, &body)?.ok_or(Error::Conflict)?;
        if let Some(cat) = target_category_for_pr(proj.remote_state, proj.is_draft) {
            ticket = move_to_category(c, tenant_id, &id, cat,
                matches!(proj.remote_state, "merged" | "closed"))?.ok_or(Error::Conflict)?;
        }
        emit(c, &actor, &ticket, "ticket.forgejo_pr_synced", &key)?;
        result.push(ticket);
        if proj.remote_state == "merged" { result.extend(unblock_dependents(c, &actor, &id)?); }
    }
    Ok(result)
}