//! Tenant-scoped reads. Example: `use codetether_api::postgres::tickets::query_repo::get_ticket;`
use super::*;
pub(super) fn parse_filters(query: Option<&str>) -> Result<[Option<String>; 6], Error> {
    let mut values: [Option<String>; 6] = Default::default();
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').ok_or(Error::Invalid)?;
        let decode = crate::conversations::session_listing_http::decode;
        let k = decode(k).ok_or(Error::Invalid)?;
        let v = decode(v).ok_or(Error::Invalid)?;
        let i = ["category", "label", "target_agent_name", "priority", "claimable_only", "limit"].iter().position(|name| *name == k).ok_or(Error::Invalid)?;
        if values[i].is_some() || v.is_empty() || v.len() > 1024 || v.chars().any(char::is_control) { return Err(Error::Invalid); }
        let valid = match i {
            0 => crate::boards::WorkflowCategory::parse(&v).is_some(),
            3 | 5 => v.bytes().all(|b| b.is_ascii_digit()) && v.parse::<u16>().is_ok_and(|n| if i == 3 { n <= 4 } else { (1..=200).contains(&n) }),
            4 => matches!(v.as_str(), "true" | "false"),
            _ => true,
        };
        if !valid { return Err(Error::Invalid); }
        values[i] = Some(v);
    }
    if values[5].is_none() { values[5] = Some("100".into()); }
    Ok(values)
}
/// Resolve a UUID or case-normalized key in one tenant.
/// ```no_run
/// # use codetether_api::{postgres::{Session, tickets::query_repo::resolve_ticket_id}};
/// # fn example(c: &mut Session) {
/// let _ = resolve_ticket_id(c, "tenant", "ENG-1");
/// # }
/// ```
pub fn resolve_ticket_id(c: &mut Session, tenant: &str, id_or_key: &str) -> Result<Option<String>, Error> {
    ticket(c, tenant, id_or_key, false)?.map(|row| text(&row, "id").map(str::to_owned)).transpose()
}
/// Ordered filtered collection, or `None` for a missing board.
/// ```no_run
/// # use codetether_api::postgres::{Session, tickets::query_repo::list_tickets};
/// # fn example(c: &mut Session) {
/// let _ = list_tickets(c, "tenant", "ENG", Some("limit=10"));
/// # }
/// ```
pub fn list_tickets(c: &mut Session, tenant: &str, board_id_or_key: &str, query: Option<&str>) -> Result<Option<Value>, Error> {
    let f = parse_filters(query)?;
    let Some(board) = board(c, tenant, board_id_or_key, false)? else { return Ok(None) };
    let found = rows(c, "SELECT to_jsonb(t)||jsonb_build_object('column_slug',col.slug,'category',col.category) FROM tickets t JOIN board_columns col ON col.id=t.column_id AND col.tenant_id=t.tenant_id AND col.board_id=t.board_id WHERE t.tenant_id=$1 AND t.board_id=$2::uuid AND ($3::text IS NULL OR col.category=$3) AND ($4::text IS NULL OR $4=ANY(t.labels)) AND ($5::text IS NULL OR t.target_agent_name=$5) AND ($6::integer IS NULL OR t.priority=$6::integer) AND (NOT COALESCE($7::boolean,false) OR (col.category='ready' AND (t.claimed_by_worker_id IS NULL OR t.claim_lease_expires_at<=now()) AND t.claim_attempts<$9::integer AND NOT EXISTS (SELECT 1 FROM ticket_dependencies d JOIN tickets src ON src.id=d.source_ticket_id AND src.tenant_id=d.tenant_id JOIN board_columns sc ON sc.id=src.column_id AND sc.tenant_id=src.tenant_id WHERE d.tenant_id=t.tenant_id AND d.target_ticket_id=t.id AND d.relation_type='blocks' AND sc.category NOT IN ('done','cancelled')))) ORDER BY t.priority ASC,t.rank ASC,t.created_at ASC,t.id ASC LIMIT $8::integer", &[Some(tenant), Some(text(&board,"id")?), f[0].as_deref(), f[1].as_deref(), f[2].as_deref(), f[3].as_deref(), f[4].as_deref(), f[5].as_deref(), Some(&integer(&board,"max_claim_attempts")?.to_string())])?;
    Ok(Some(Value::Array(found.into_iter().map(Value::Object).collect())))
}
/// Hydrate links and the latest fifty comments without crossing tenant scope.
/// ```no_run
/// # use codetether_api::postgres::{Session, tickets::query_repo::get_ticket};
/// # fn example(c: &mut Session) {
/// let _ = get_ticket(c, "tenant", "ENG-1");
/// # }
/// ```
pub fn get_ticket(c: &mut Session, tenant: &str, id_or_key: &str) -> Result<Option<Object>, Error> {
    let Some(id) = resolve_ticket_id(c, tenant, id_or_key)? else { return Ok(None) };
    one(c, "SELECT to_jsonb(t)||jsonb_build_object('column_slug',col.slug,'category',col.category,'dependencies',COALESCE((SELECT jsonb_agg(to_jsonb(d)) FROM ticket_dependencies d WHERE d.tenant_id=t.tenant_id AND d.target_ticket_id=t.id),'[]'::jsonb),'task_links',COALESCE((SELECT jsonb_agg(to_jsonb(l)) FROM ticket_task_links l WHERE l.tenant_id=t.tenant_id AND l.ticket_id=t.id),'[]'::jsonb),'forgejo_links',COALESCE((SELECT jsonb_agg(to_jsonb(l)) FROM ticket_forgejo_links l WHERE l.tenant_id=t.tenant_id AND l.ticket_id=t.id),'[]'::jsonb),'comments',COALESCE((SELECT jsonb_agg(to_jsonb(cm) ORDER BY cm.created_at DESC,cm.id DESC) FROM (SELECT * FROM ticket_comments cc WHERE cc.tenant_id=t.tenant_id AND cc.ticket_id=t.id ORDER BY cc.created_at DESC,cc.id DESC LIMIT 50) cm),'[]'::jsonb)) FROM tickets t JOIN board_columns col ON col.id=t.column_id AND col.tenant_id=t.tenant_id AND col.board_id=t.board_id WHERE t.tenant_id=$1 AND t.id=$2::uuid", &[Some(tenant),Some(&id)])
}