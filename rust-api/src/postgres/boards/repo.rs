//! Board persistence in a caller-owned tenant transaction; example: `list_boards(c, tenant, false)?`.
use super::{auth::{Actor, is_uuid}, columns_repo::{seed_default_columns, list_columns}};
use crate::{boards::{ForgejoSyncMode, keys::validate_board_key}, json::{Object, Value},
    postgres::{Session, execution_claim::{Error, one, rows}}};
fn text<'a>(body: &'a Object, key: &str) -> Result<&'a str, Error> {
    match body.get(key) { Some(Value::String(s)) => Ok(s), _ => Err(Error::Invalid) }
}
fn settings(body: &Object) -> Result<Vec<(String, &'static str, Option<String>)>, Error> {
    body.iter().map(|(key, value)| {
        let cast = match key.as_str() {
            "name" | "description" | "default_forgejo_repo" | "forgejo_issue_sync_mode" | "workspace_id" => "text",
            "auto_dispatch_ready" | "auto_merge_on_gate_pass" => "boolean",
            "max_spawn_depth" | "max_children_per_ticket" | "default_lease_seconds" | "max_claim_attempts" => "integer",
            _ => return Err(Error::Invalid),
        };
        let val = match (cast, value) {
            ("text", Value::String(s)) if !s.contains('\0') => {
                if key == "name" && (s.trim().is_empty() || s.chars().count() > 128) { return Err(Error::Invalid); }
                if key == "forgejo_issue_sync_mode" && ForgejoSyncMode::parse(s).is_none() { return Err(Error::Invalid); }
                Some(s.clone())
            }
            ("text", Value::Null) if matches!(key.as_str(), "default_forgejo_repo" | "workspace_id") => None,
            ("boolean", Value::Bool(b)) => Some(b.to_string()),
            ("integer", Value::Number(n)) => {
                let n = n.as_str().parse::<i32>().map_err(|_| Error::Invalid)?;
                let (min, max) = match key.as_str() { "max_spawn_depth" => (1,16), "max_children_per_ticket" => (1,200), "default_lease_seconds" => (60,86400), _ => (1,50) };
                if !(min..=max).contains(&n) { return Err(Error::Invalid); } Some(n.to_string())
            }
            _ => return Err(Error::Invalid),
        }; Ok((key.clone(), cast, val))
    }).collect()
}
/// Create and seed a board; example: `create_board(c, actor, &body)?` with `{"key":"ENG","name":"Engineering"}`.
pub fn create_board(c: &mut Session, actor: &Actor, body: &Object) -> Result<Object, Error> {
    let key = text(body, "key")?;
    if !validate_board_key(key) { return Err(Error::Invalid); }
    let name = text(body, "name")?;
    let mut patch = body.clone(); patch.remove("key"); settings(&patch)?;
    let row = one(c, "WITH inserted AS (INSERT INTO boards(tenant_id,key,name,created_by_type,created_by_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT (tenant_id,key) DO NOTHING RETURNING *) SELECT to_jsonb(inserted) FROM inserted", &[Some(&actor.tenant_id),Some(key),Some(name),Some(actor.actor_type),Some(&actor.user_id)])?.ok_or(Error::Conflict)?;
    let id = text(&row, "id")?;
    seed_default_columns(c, &actor.tenant_id, id)?;
    update_board(c, &actor.tenant_id, id, &patch)?.ok_or(Error::Conflict)
}
/// List tenant boards, excluding archives by default; example: `list_boards(c, "tenant-1", false)?`.
pub fn list_boards(c: &mut Session, tenant: &str, include_archived: bool) -> Result<Value, Error> {
    Ok(Value::Array(rows(c, "SELECT to_jsonb(b) FROM boards b WHERE tenant_id=$1 AND ($2::boolean OR archived_at IS NULL) ORDER BY created_at,id", &[Some(tenant),Some(if include_archived { "true" } else { "false" })])?.into_iter().map(Value::Object).collect()))
}
/// Resolve and lock by UUID or uppercase key, including columns; example: `get_board(c, tenant, "ENG")?`.
pub fn get_board(c: &mut Session, tenant: &str, id_or_key: &str) -> Result<Option<Object>, Error> {
    let key = id_or_key.to_ascii_uppercase();
    let predicate = if is_uuid(id_or_key) { "id=$2::uuid" } else {
        if !validate_board_key(&key) { return Err(Error::Invalid); } "key=$2"
    };
    let Some(mut row) = one(c, &format!("SELECT to_jsonb(b) FROM boards b WHERE tenant_id=$1 AND {predicate} FOR UPDATE"), &[Some(tenant),Some(&key)])? else { return Ok(None); };
    let columns = list_columns(c, tenant, text(&row, "id")?)?;
    row.insert("columns".into(), columns); Ok(Some(row))
}
/// Patch only validated mutable settings; example: `update_board(c, tenant, "ENG", &body)?` with `{"name":"Team"}`.
pub fn update_board(c: &mut Session, tenant: &str, id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> {
    let changes = settings(body)?;
    let Some(row) = get_board(c, tenant, id_or_key)? else { return Ok(None); };
    if changes.is_empty() { return Ok(Some(row)); }
    let mut values = vec![Some(tenant.to_owned()), Some(text(&row,"id")?.to_owned())];
    let mut assignments = vec!["updated_at=NOW()".to_owned()];
    for (key, cast, value) in changes {
        values.push(value); assignments.push(format!("{key}=${}::{cast}", values.len()));
    }
    let args: Vec<_> = values.iter().map(Option::as_deref).collect();
    one(c, &format!("WITH changed AS (UPDATE boards SET {} WHERE tenant_id=$1 AND id=$2::uuid RETURNING id) SELECT to_jsonb(changed) FROM changed", assignments.join(",")), &args)?.ok_or(Error::Conflict)?;
    get_board(c, tenant, text(&row, "id")?)
}
/// Soft-delete a board; example: `assert!(archive_board(c, tenant, "ENG")?);` for an existing board.
pub fn archive_board(c: &mut Session, tenant: &str, id_or_key: &str) -> Result<bool, Error> {
    let Some(row) = get_board(c, tenant, id_or_key)? else { return Ok(false); };
    Ok(one(c, "WITH changed AS (UPDATE boards SET archived_at=NOW(),updated_at=NOW() WHERE tenant_id=$1 AND id=$2::uuid RETURNING id) SELECT to_jsonb(changed) FROM changed", &[Some(tenant),Some(text(&row,"id")?)])?.is_some())
}