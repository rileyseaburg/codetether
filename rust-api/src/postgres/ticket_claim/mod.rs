//! Lease-backed ticket execution; repositories use caller-owned tenant transactions.
//! Example: `use codetether_api::postgres::ticket_claim::routes::parse_route;`
/// Atomic claims. Example: `use codetether_api::postgres::ticket_claim::claim_repo;`
pub mod claim_repo;
/// HTTP dispatch. Example: `use codetether_api::postgres::ticket_claim::http;`
pub mod http;
/// Fenced lease changes. Example: `use codetether_api::postgres::ticket_claim::lease_repo;`
pub mod lease_repo;
/// Exact routes. Example: `use codetether_api::postgres::ticket_claim::routes;`
pub mod routes;
#[cfg(test)]
mod tests;
use crate::{boards::{ClaimRole, WorkflowCategory}, ids::Uuid, json::{self, Object, Value},
    postgres::{Session, boards::auth::{Actor, is_uuid}, execution_claim::{Error, one},
    tickets::{comments_repo::{add_comment, record_event}, query_repo::resolve_ticket_id}}};
fn text<'a>(b: &'a Object, key: &str) -> Result<&'a str, Error> {
    match b.get(key) { Some(Value::String(s)) if !s.contains('\0') => Ok(s), _ => Err(Error::Invalid) }
}
fn integer(b: &Object, key: &str) -> Result<i64, Error> {
    match b.get(key) { Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid), _ => Err(Error::Invalid) }
}
fn optional<'a>(b: &'a Object, key: &str) -> Result<Option<&'a str>, Error> {
    if b.contains_key(key) { text(b,key).map(Some) } else { Ok(None) }
}
fn lease(b: &Object, default: i64) -> Result<i64, Error> {
    let n = if b.contains_key("lease_seconds") { integer(b,"lease_seconds")? } else { default };
    if (60..=86400).contains(&n) { Ok(n) } else { Err(Error::Invalid) }
}
fn validate(b: &Object, action: &str) -> Result<(), Error> {
    let allowed: &[&str] = match action {
        "claim" => &["worker_id","agent_name","role","lease_seconds","capabilities","models_supported"],
        "heartbeat" => &["worker_id","claim_epoch","lease_seconds"],
        "release" => &["claim_epoch","to_category","reason"],
        "handoff" => &["claim_epoch","to_category","summary","target_agent_name","required_capabilities","preferred_session_id"],
        _ => return Err(Error::Invalid),
    };
    if b.keys().any(|k| !allowed.contains(&k.as_str())) { return Err(Error::Invalid); }
    if matches!(action,"claim"|"heartbeat") {
        let w = text(b,"worker_id")?;
        if w.trim().is_empty() || w.chars().count()>256 { return Err(Error::Invalid); }
        lease(b,600)?;
    }
    if action=="claim" { ClaimRole::parse(optional(b,"role")?.unwrap_or("implement")).ok_or(Error::Invalid)?; }
    else if integer(b,"claim_epoch")?<=0 { return Err(Error::Invalid); }
    for key in ["agent_name","reason","target_agent_name","preferred_session_id"] { optional(b,key)?; }
    for key in ["capabilities","models_supported","required_capabilities"] {
        if let Some(v) = b.get(key) {
            match v { Value::Array(a) if a.iter().all(|v| matches!(v,Value::String(s) if !s.contains('\0'))) => (), _ => return Err(Error::Invalid) }
        }
    }
    if matches!(action,"release"|"handoff") {
        let category = text(b,"to_category")?;
        if !(if action=="release" { &["ready","blocked"][..] } else { &["ready","in_review","changes_requested"][..] }).contains(&category) { return Err(Error::Invalid); }
    }
    if action=="handoff" && !(1..=8000).contains(&text(b,"summary")?.chars().count()) { return Err(Error::Invalid); }
    Ok(())
}
fn destination(c: &mut Session, actor: &Actor, board: &str, category: &str, ticket: &str) -> Result<String, Error> {
    let dest = one(c,"SELECT to_jsonb(col) FROM board_columns col WHERE tenant_id=$1 AND board_id=$2::uuid AND category=$3 ORDER BY position,id LIMIT 1 FOR UPDATE", &[Some(&actor.tenant_id),Some(board),Some(category)])?.ok_or(Error::Conflict)?;
    let id = text(&dest,"id")?;
    if dest.get("wip_limit").is_some_and(|v| *v!=Value::Null) {
        let count = one(c,"SELECT jsonb_build_object('n',count(*)) FROM tickets WHERE tenant_id=$1 AND column_id=$2::uuid AND id<>$3::uuid", &[Some(&actor.tenant_id),Some(id),Some(ticket)])?.ok_or(Error::Unavailable)?;
        if integer(&count,"n")?>=integer(&dest,"wip_limit")? { return Err(Error::Conflict); }
    }
    Ok(id.to_owned())
}