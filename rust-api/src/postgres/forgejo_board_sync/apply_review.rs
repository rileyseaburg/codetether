//! Review and CI synchronization in the caller's transaction; errors require rollback.
//! Example: `use codetether_api::postgres::forgejo_board_sync::apply_review;`
use std::collections::BTreeSet;
use super::{emit, move_to_category, pending, webhook_actor};
use crate::{boards::WorkflowCategory, forgejo::board_projection::{ReviewProjection, StatusProjection},
    json::{Object, Value}, postgres::{Session, execution_claim::{Error, rows},
        ticket_forgejo::repo::{find_ticket_ids_for_pr, find_ticket_ids_for_sha},
        tickets::comments_repo::add_comment}};

/// Ignore bot echoes; apply a review and its optional comment only once per ticket.
/// ```no_run
/// # use codetether_api::{forgejo::board_projection::ReviewProjection, postgres::{Session, forgejo_board_sync::apply_review::apply_review_projection}};
/// fn apply(c: &mut Session, p: &ReviewProjection) { let _ = apply_review_projection(c, "tenant", p, "delivery-1"); }
/// ```
pub fn apply_review_projection(c: &mut Session, tenant_id: &str, proj: &ReviewProjection, dedupe_key: &str) -> Result<Vec<Object>, Error> {
    if proj.is_echo { return Ok(vec![]); }
    let ids: BTreeSet<_> = find_ticket_ids_for_pr(c, tenant_id, &proj.repository, proj.pr_number)?.into_iter().collect();
    let actor = webhook_actor(tenant_id);
    let number = proj.pr_number.to_string();
    let mut result = Vec::new();
    for id in ids {
        let key = format!("fg_review:{dedupe_key}:{id}");
        let Some(mut ticket) = pending(c, tenant_id, &id, &key)? else { continue };
        let changed = rows(c, "WITH changed AS (UPDATE ticket_forgejo_links SET review_verdict=$5, \
            last_synced_at=NOW(),updated_at=NOW() WHERE tenant_id=$1 AND ticket_id=$2::uuid \
            AND repository=$3 AND link_type='pull_request' AND external_number=$4::bigint \
            RETURNING id) SELECT to_jsonb(changed) FROM changed",
            &[Some(tenant_id), Some(&id), Some(&proj.repository), Some(&number), Some(proj.verdict)])?;
        if changed.is_empty() { continue; }
        if proj.verdict == "changes_requested" {
            ticket = move_to_category(c, tenant_id, &id, WorkflowCategory::ChangesRequested, true)?.ok_or(Error::Conflict)?;
        }
        if !proj.summary.is_empty() {
            let body = Object::from([("body".into(), Value::String(proj.summary.clone())),
                ("comment_kind".into(), Value::String("review_summary".into()))]);
            add_comment(c, &actor, &id, &body)?.ok_or(Error::Conflict)?;
        }
        ticket.insert("review_verdict".into(), Value::String(proj.verdict.into()));
        emit(c, &actor, &ticket, "ticket.forgejo_review_synced", &key)?;
        result.push(ticket);
    }
    Ok(result)
}
/// Update only links matching the tenant, repository and head SHA, with deduped audit.
/// ```no_run
/// # use codetether_api::{forgejo::board_projection::StatusProjection, postgres::{Session, forgejo_board_sync::apply_review::apply_status_projection}};
/// fn apply(c: &mut Session, p: &StatusProjection) { let _ = apply_status_projection(c, "tenant", p, "delivery-2"); }
/// ```
pub fn apply_status_projection(c: &mut Session, tenant_id: &str, proj: &StatusProjection, dedupe_key: &str) -> Result<Vec<Object>, Error> {
    let ids: BTreeSet<_> = find_ticket_ids_for_sha(c, tenant_id, &proj.repository, &proj.head_sha)?.into_iter().collect();
    let actor = webhook_actor(tenant_id);
    let mut result = Vec::new();
    for id in ids {
        let key = format!("fg_status:{dedupe_key}:{id}");
        let Some(mut ticket) = pending(c, tenant_id, &id, &key)? else { continue };
        let changed = rows(c, "WITH changed AS (UPDATE ticket_forgejo_links SET ci_state=$5, \
            last_synced_at=NOW(),updated_at=NOW() WHERE tenant_id=$1 AND ticket_id=$2::uuid \
            AND repository=$3 AND head_sha=$4 RETURNING id) SELECT to_jsonb(changed) FROM changed",
            &[Some(tenant_id), Some(&id), Some(&proj.repository), Some(&proj.head_sha), Some(proj.ci_state)])?;
        if changed.is_empty() { continue; }
        ticket.insert("ci_state".into(), Value::String(proj.ci_state.into()));
        emit(c, &actor, &ticket, "ticket.forgejo_status_synced", &key)?;
        result.push(ticket);
    }
    Ok(result)
}