//! Lease recovery and terminal-link synchronization in caller-owned transactions.
//! Callers set tenant RLS, commit success and roll back errors; no routine commits.
//! Example: `use codetether_api::postgres::board_reaper::system_actor;`
/// Lease reclamation. Example: `use codetether_api::postgres::board_reaper::reaper;`
pub mod reaper;
/// Terminal task links. Example: `use codetether_api::postgres::board_reaper::task_sync;`
pub mod task_sync;
/// Dependency release. Example: `use codetether_api::postgres::board_reaper::unblocker;`
pub mod unblocker;
#[cfg(test)]
mod tests;

use crate::{boards::WorkflowCategory, json::{Object, Value},
    postgres::{Session, boards::auth::Actor, execution_claim::{Error, one}}};

/// Construct the tenant-scoped reaper identity.
/// ```
/// let actor = codetether_api::postgres::board_reaper::system_actor("tenant-1");
/// assert_eq!((actor.user_id.as_str(), actor.actor_type), ("board-reaper", "system"));
/// ```
pub fn system_actor(tenant_id: &str) -> Actor {
    Actor { tenant_id: tenant_id.into(), user_id: "board-reaper".into(), actor_type: "system" }
}

fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) { Some(Value::String(s)) => Ok(s), _ => Err(Error::Unavailable) }
}

fn integer(row: &Object, key: &str) -> Result<i64, Error> {
    match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    }
}

fn destination(c: &mut Session, tenant: &str, board: &str, category: WorkflowCategory) -> Result<String, Error> {
    let row = one(c, "SELECT jsonb_build_object('id',col.id) FROM board_columns col \
        WHERE col.tenant_id=$1 AND col.board_id=$2::uuid AND col.category=$3 \
        ORDER BY col.position,col.id LIMIT 1 FOR SHARE OF col",
        &[Some(tenant), Some(board), Some(category.as_str())])?.ok_or(Error::Invalid)?;
    Ok(text(&row, "id")?.into())
}