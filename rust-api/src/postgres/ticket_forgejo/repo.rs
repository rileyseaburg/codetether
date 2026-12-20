//! Parameterized tenant-scoped SQL; callers own the transaction and commit.
//! Examples assume the separately owned PostgreSQL module-registration step.
//! Example: `use codetether_api::postgres::ticket_forgejo::repo::upsert_link;`
use super::{validate_link_body, validate_repo_slug};
use crate::{json::{self, Object, Value}, postgres::{Session, boards::auth::Actor,
    execution_claim::{Error, one, rows}, tickets::{comments_repo::record_event, query_repo::resolve_ticket_id}}};

/// Attach/update a link and audit event atomically; omitted metadata is preserved.
/// ```no_run
/// # use codetether_api::{json::Object, postgres::{Session, boards::auth::Actor, ticket_forgejo::repo::upsert_link}};
/// fn attach(c: &mut Session, a: &Actor, b: &Object) { let _ = upsert_link(c, a, "ENG-1", b); }
/// ```
pub fn upsert_link(c: &mut Session, actor: &Actor, ticket_id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> {
    validate_link_body(body)?;
    let Some(id) = resolve_ticket_id(c, &actor.tenant_id, ticket_id_or_key)? else { return Ok(None) };
    let Some(ticket) = one(c, "SELECT jsonb_build_object('board_id',board_id) FROM tickets WHERE tenant_id=$1 AND id=$2::uuid FOR UPDATE", &[Some(&actor.tenant_id), Some(&id)])? else { return Ok(None) };
    let Some(Value::String(board)) = ticket.get("board_id") else { return Err(Error::Unavailable) };
    // Identifiers below are safe only after the exhaustive field validation above.
    let keys: Vec<&str> = body.keys().map(String::as_str).collect();
    let values = keys.iter().map(|key| match *key {
        "external_number" => format!("($3::jsonb->>'{key}')::bigint"),
        "is_draft" | "mergeable" => format!("($3::jsonb->>'{key}')::boolean"),
        "ci_checks" => format!("$3::jsonb->'{key}'"),
        _ => format!("$3::jsonb->>'{key}'"),
    }).collect::<Vec<_>>().join(",");
    let target = if matches!(body.get("external_number"), Some(Value::Number(_))) {
        Some("(tenant_id,repository,link_type,external_number) WHERE external_number IS NOT NULL")
    } else if matches!(body.get("link_type"), Some(Value::String(s)) if s == "branch") && matches!(body.get("branch_name"), Some(Value::String(_))) {
        Some("(tenant_id,repository,branch_name) WHERE link_type='branch' AND branch_name IS NOT NULL")
    } else { None };
    let conflict = target.map(|target| format!(" ON CONFLICT {target} DO UPDATE SET ticket_id=EXCLUDED.ticket_id,{},last_synced_at=now(),updated_at=now()",
        keys.iter().map(|key| format!("{key}=EXCLUDED.{key}")).collect::<Vec<_>>().join(","))).unwrap_or_default();
    let sql = format!("WITH saved AS (INSERT INTO ticket_forgejo_links (tenant_id,ticket_id,{}) VALUES ($1,$2::uuid,{values}){conflict} RETURNING *) SELECT to_jsonb(saved) FROM saved", keys.join(","));
    let payload = json::encode(&Value::Object(body.clone()));
    let link = one(c, &sql, &[Some(&actor.tenant_id), Some(&id), Some(&payload)])?.ok_or(Error::Unavailable)?;
    record_event(c, actor, board, &id, "ticket.forgejo_linked", None, None, &Value::Object(link.clone()))?;
    Ok(Some(link))
}

/// List links in creation order; a missing or foreign ticket returns `None`.
/// ```no_run
/// # use codetether_api::postgres::{Session, ticket_forgejo::repo::list_links};
/// fn list(c: &mut Session) { let _ = list_links(c, "tenant", "ENG-1"); }
/// ```
pub fn list_links(c: &mut Session, tenant: &str, ticket_id_or_key: &str) -> Result<Option<Value>, Error> {
    let Some(id) = resolve_ticket_id(c, tenant, ticket_id_or_key)? else { return Ok(None) };
    let links = rows(c, "SELECT to_jsonb(l) FROM ticket_forgejo_links l WHERE tenant_id=$1 AND ticket_id=$2::uuid ORDER BY created_at ASC,id ASC", &[Some(tenant), Some(&id)])?;
    Ok(Some(Value::Array(links.into_iter().map(Value::Object).collect())))
}
/// Find only this tenant's tickets linked to the numbered pull request.
/// ```no_run
/// # use codetether_api::postgres::{Session, ticket_forgejo::repo::find_ticket_ids_for_pr};
/// fn find(c: &mut Session) { let _ = find_ticket_ids_for_pr(c, "tenant", "owner/repo", 7); }
/// ```
pub fn find_ticket_ids_for_pr(c: &mut Session, tenant: &str, repository: &str, pr_number: u64) -> Result<Vec<String>, Error> {
    if !validate_repo_slug(repository) || pr_number == 0 || pr_number > i64::MAX as u64 { return Err(Error::Invalid); }
    ids(c, tenant, repository, "link_type='pull_request' AND external_number=$3::bigint", &pr_number.to_string())
}
/// Find distinct tickets for a head SHA, without crossing tenant or repository.
/// ```no_run
/// # use codetether_api::postgres::{Session, ticket_forgejo::repo::find_ticket_ids_for_sha};
/// fn find(c: &mut Session) { let _ = find_ticket_ids_for_sha(c, "tenant", "owner/repo", "abc123"); }
/// ```
pub fn find_ticket_ids_for_sha(c: &mut Session, tenant: &str, repository: &str, head_sha: &str) -> Result<Vec<String>, Error> {
    if !validate_repo_slug(repository) || head_sha.is_empty() || head_sha.contains('\0') { return Err(Error::Invalid); }
    ids(c, tenant, repository, "head_sha=$3", head_sha)
}
fn ids(c: &mut Session, tenant: &str, repository: &str, predicate: &str, value: &str) -> Result<Vec<String>, Error> {
    let sql = format!("SELECT DISTINCT jsonb_build_object('ticket_id',ticket_id) FROM ticket_forgejo_links WHERE tenant_id=$1 AND repository=$2 AND {predicate}");
    rows(c, &sql, &[Some(tenant), Some(repository), Some(value)])?.into_iter().map(|row|
        match row.get("ticket_id") { Some(Value::String(id)) => Ok(id.clone()), _ => Err(Error::Unavailable) }).collect()
}