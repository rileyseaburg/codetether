//! Tenant-scoped repositories; callers own transaction commit/rollback.
//! Examples assume the separately owned PostgreSQL module-registration step.
//! Example: `use codetether_api::postgres::tickets::routes::parse_route;`
/// Comment/event writes. Example: `use codetether_api::postgres::tickets::comments_repo;`
pub mod comments_repo;
/// Creation. Example: `use codetether_api::postgres::tickets::create_repo;`
pub mod create_repo;
/// DAG writes. Example: `use codetether_api::postgres::tickets::deps_repo;`
pub mod deps_repo;
/// HTTP entry points. Example: `use codetether_api::postgres::tickets::http;`
pub mod http;
/// Versioned updates. Example: `use codetether_api::postgres::tickets::mutate_repo;`
pub mod mutate_repo;
/// Reads. Example: `use codetether_api::postgres::tickets::query_repo;`
pub mod query_repo;
/// Routes. Example: `use codetether_api::postgres::tickets::routes;`
pub mod routes;
#[cfg(test)]
mod tests;
use crate::{json::{self, Object, Value}, postgres::{Session, execution_claim::{Error, one, rows}}};
use crate::postgres::boards::auth::{Actor, is_uuid};
fn text<'a>(body: &'a Object, key: &str) -> Result<&'a str, Error> {
    match body.get(key) { Some(Value::String(s)) if !s.contains('\0') => Ok(s), _ => Err(Error::Invalid) }
}
fn optional_text<'a>(body: &'a Object, key: &str) -> Result<Option<&'a str>, Error> {
    match body.get(key) { None | Some(Value::Null) => Ok(None), _ => text(body, key).map(Some) }
}
fn integer(body: &Object, key: &str) -> Result<i64, Error> {
    match body.get(key) { Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid), _ => Err(Error::Invalid) }
}
fn strings(body: &Object, key: &str) -> Result<Vec<String>, Error> {
    match body.get(key) {
        None => Ok(vec![]),
        Some(Value::Array(a)) => a.iter().map(|v| match v { Value::String(s) if !s.contains('\0') => Ok(s.clone()), _ => Err(Error::Invalid) }).collect(),
        _ => Err(Error::Invalid),
    }
}
fn required(row: Option<Object>) -> Result<Object, Error> { row.ok_or(Error::Invalid) }
fn board(c: &mut Session, tenant: &str, key: &str, lock: bool) -> Result<Option<Object>, Error> {
    let id = is_uuid(key).then_some(key);
    let sql = format!("SELECT to_jsonb(b) FROM boards b WHERE b.tenant_id=$1 AND (b.id=$2::uuid OR ($2::uuid IS NULL AND b.key=upper($3))){}", if lock { " FOR UPDATE" } else { "" });
    one(c, &sql, &[Some(tenant), id, Some(key)])
}
fn ticket(c: &mut Session, tenant: &str, key: &str, lock: bool) -> Result<Option<Object>, Error> {
    let id = is_uuid(key).then_some(key);
    let sql = format!("SELECT to_jsonb(t) FROM tickets t WHERE t.tenant_id=$1 AND (t.id=$2::uuid OR ($2::uuid IS NULL AND t.ticket_key=upper($3))){}", if lock { " FOR UPDATE" } else { "" });
    one(c, &sql, &[Some(tenant), id, Some(key)])
}
fn priority(body: &Object) -> Result<u8, Error> {
    let value = if body.contains_key("priority") { integer(body, "priority")? } else { 2 };
    let value = u8::try_from(value).map_err(|_| Error::Invalid)?;
    crate::boards::Priority::new(value).map(|p| p.value()).ok_or(Error::Invalid)
}
fn validate_content(body: &Object) -> Result<(), Error> {
    if body.contains_key("title") && !crate::boards::keys::validate_title(text(body, "title")?) { return Err(Error::Invalid); }
    if body.contains_key("description") { crate::boards::guardrails::validate_description(text(body, "description")?).map_err(|_| Error::Invalid)?; }
    if body.contains_key("priority") { priority(body)?; }
    for key in ["labels", "required_capabilities"] { if body.contains_key(key) { strings(body, key)?; } }
    for key in ["target_agent_name", "target_worker_id", "workspace_id", "model_ref", "blocked_reason"] { optional_text(body, key)?; }
    if let Some(v) = body.get("rank") {
        match v { Value::Number(n) if n.as_str().parse::<f64>().is_ok_and(f64::is_finite) => (), _ => return Err(Error::Invalid) }
    }
    Ok(())
}