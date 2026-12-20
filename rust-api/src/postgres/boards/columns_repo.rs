//! Workflow columns within a tenant transaction; example: `list_columns(c, tenant, board_id)?`.
use crate::{boards::{WorkflowCategory, keys::validate_slug}, json::{self, Object, Value},
    postgres::{Session, execution_claim::{Error, one, rows}}};
/// Seed the seven standard stages; example: `seed_default_columns(c, tenant, board_id)?` after board creation.
pub fn seed_default_columns(c: &mut Session, tenant: &str, board_id: &str) -> Result<(), Error> {
    one(c, "WITH inserted AS (INSERT INTO board_columns(tenant_id,board_id,slug,name,category,position,is_default_entry) SELECT $1,$2::uuid,v.slug,v.name,v.slug,v.position,v.position=0 FROM (VALUES ('backlog','Backlog',0),('ready','Ready',1),('in_progress','In Progress',2),('in_review','In Review',3),('changes_requested','Changes Requested',4),('blocked','Blocked',5),('done','Done',6)) v(slug,name,position) JOIN boards b ON b.id=$2::uuid AND b.tenant_id=$1 RETURNING id) SELECT jsonb_build_object('count',count(*)) FROM inserted", &[Some(tenant),Some(board_id)])?.ok_or(Error::Unavailable)?;
    Ok(())
}
/// Ordered columns and live ticket counts; example: `list_columns(c, "tenant-1", board_id)?`.
pub fn list_columns(c: &mut Session, tenant: &str, board_id: &str) -> Result<Value, Error> {
    Ok(Value::Array(rows(c, "SELECT to_jsonb(c)||jsonb_build_object('ticket_count',(SELECT count(*) FROM tickets t WHERE t.tenant_id=$1 AND t.board_id=c.board_id AND t.column_id=c.id)) FROM board_columns c JOIN boards b ON b.id=c.board_id AND b.tenant_id=c.tenant_id WHERE c.tenant_id=$1 AND c.board_id=$2::uuid ORDER BY c.position ASC", &[Some(tenant),Some(board_id)])?.into_iter().map(Value::Object).collect()))
}
fn text<'a>(body: &'a Object, key: &str) -> Result<&'a str, Error> {
    match body.get(key) { Some(Value::String(s)) => Ok(s), _ => Err(Error::Invalid) }
}
/// Replace by slug while preserving retained IDs; example: `replace_columns(c, tenant, board_id, &body)?`.
/// Body example: `{"columns":[{"slug":"ready","name":"Ready","category":"ready"},{"slug":"done","name":"Done","category":"done"}]}`.
pub fn replace_columns(c: &mut Session, tenant: &str, board_id: &str, body: &Object) -> Result<Value, Error> {
    if body.keys().any(|k| k != "columns") { return Err(Error::Invalid); }
    let Some(Value::Array(columns)) = body.get("columns") else { return Err(Error::Invalid); };
    if columns.is_empty() || columns.len() > 20 { return Err(Error::Invalid); }
    let mut slugs = std::collections::BTreeSet::new();
    let (mut ready, mut done) = (false, false);
    for value in columns {
        let Value::Object(col) = value else { return Err(Error::Invalid); };
        if col.keys().any(|k| !["slug","name","category","wip_limit","is_default_entry"].contains(&k.as_str())) { return Err(Error::Invalid); }
        let (slug, name) = (text(col,"slug")?, text(col,"name")?);
        if !validate_slug(slug) || !slugs.insert(slug) || name.trim().is_empty() || name.chars().count() > 64 || name.contains('\0') { return Err(Error::Invalid); }
        let category = WorkflowCategory::parse(text(col,"category")?).ok_or(Error::Invalid)?;
        ready |= category == WorkflowCategory::Ready; done |= category == WorkflowCategory::Done;
        match col.get("wip_limit") {
            None | Some(Value::Null) => (),
            Some(Value::Number(n)) if n.as_str().parse::<i32>().is_ok_and(|n| n > 0) => (),
            _ => return Err(Error::Invalid),
        }
        if !matches!(col.get("is_default_entry"), None | Some(Value::Bool(_))) { return Err(Error::Invalid); }
    }
    if !ready || !done { return Err(Error::Invalid); }
    one(c,"SELECT to_jsonb(b) FROM boards b WHERE tenant_id=$1 AND id=$2::uuid FOR UPDATE",&[Some(tenant),Some(board_id)])?.ok_or(Error::Conflict)?;
    let old = rows(c,"SELECT to_jsonb(c) FROM board_columns c WHERE tenant_id=$1 AND board_id=$2::uuid ORDER BY position FOR UPDATE",&[Some(tenant),Some(board_id)])?;
    let encoded = json::encode(&Value::Array(columns.clone()));
    let args = [Some(tenant),Some(board_id),Some(encoded.as_str())];
    if one(c,"SELECT jsonb_build_object('occupied',true) FROM tickets t JOIN board_columns c ON c.id=t.column_id AND c.tenant_id=t.tenant_id AND c.board_id=t.board_id WHERE t.tenant_id=$1 AND t.board_id=$2::uuid AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements($3::jsonb) v WHERE v->>'slug'=c.slug) LIMIT 1",&args)?.is_some() { return Err(Error::Conflict); }
    // Free temporary positions avoid the immediate UNIQUE(board_id,position) constraint.
    let mut occupied = std::collections::BTreeSet::new();
    for row in &old {
        let Some(Value::Number(n)) = row.get("position") else { return Err(Error::Unavailable); };
        occupied.insert(n.as_str().parse::<i32>().map_err(|_| Error::Unavailable)?);
    }
    for row in &old {
        let next = (20..=i32::MAX).find(|p| !occupied.contains(p)).ok_or(Error::Conflict)?;
        let Some(Value::Number(n)) = row.get("position") else { return Err(Error::Unavailable); };
        one(c,"WITH changed AS (UPDATE board_columns SET position=$4::integer WHERE tenant_id=$1 AND board_id=$2::uuid AND id=$3::uuid RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(tenant),Some(board_id),Some(text(row,"id")?),Some(&next.to_string())])?.ok_or(Error::Conflict)?;
        occupied.remove(&n.as_str().parse::<i32>().map_err(|_| Error::Unavailable)?); occupied.insert(next);
    }
    one(c,"WITH removed AS (DELETE FROM board_columns c WHERE tenant_id=$1 AND board_id=$2::uuid AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements($3::jsonb) v WHERE v->>'slug'=c.slug) RETURNING id) SELECT jsonb_build_object('count',count(*)) FROM removed",&args)?.ok_or(Error::Unavailable)?;
    one(c,"WITH changed AS (INSERT INTO board_columns(tenant_id,board_id,slug,name,category,position,wip_limit,is_default_entry) SELECT $1,$2::uuid,v->>'slug',v->>'name',v->>'category',(i-1)::integer,(v->>'wip_limit')::integer,COALESCE((v->>'is_default_entry')::boolean,false) FROM jsonb_array_elements($3::jsonb) WITH ORDINALITY AS a(v,i) WHERE true ON CONFLICT (board_id,slug) DO UPDATE SET name=EXCLUDED.name,category=EXCLUDED.category,position=EXCLUDED.position,wip_limit=EXCLUDED.wip_limit,is_default_entry=EXCLUDED.is_default_entry,updated_at=NOW() WHERE board_columns.tenant_id=$1 RETURNING id) SELECT jsonb_build_object('count',count(*)) FROM changed",&args)?.ok_or(Error::Unavailable)?;
    list_columns(c, tenant, board_id)
}