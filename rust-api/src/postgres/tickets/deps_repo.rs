//! Serialized dependency DAG writes in the caller's tenant transaction.
//! Example: `use codetether_api::postgres::tickets::deps_repo::add_dependency;`
use super::*;
use super::comments_repo::record_event;
const MAX_DEPTH: i64 = 64;
pub(super) fn graph_lock(c: &mut Session, tenant: &str) -> Result<(), Error> {
    required(one(c,"SELECT jsonb_build_object('locked',true) FROM pg_advisory_xact_lock(hashtextextended($1,72405))", &[Some(tenant)])?)?;
    Ok(())
}
/// Add an incoming edge; duplicate edges return their existing row without an event.
/// ```no_run
/// # use codetether_api::{json::{Object,Value}, postgres::{Session,boards::auth::Actor,tickets::deps_repo::add_dependency}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let body = Object::from([("source_ticket".into(),Value::String("ENG-1".into())),("relation_type".into(),Value::String("blocks".into()))]);
/// let _ = add_dependency(c,a,"ENG-2",&body);
/// # }
/// ```
pub fn add_dependency(c: &mut Session, actor: &Actor, target_id_or_key: &str, body: &Object) -> Result<Object, Error> {
    if body.keys().any(|k| !["source_ticket","relation_type"].contains(&k.as_str())) { return Err(Error::Invalid); }
    let source_key = text(body,"source_ticket")?;
    let relation = text(body,"relation_type")?;
    let kind = crate::boards::RelationType::parse(relation).ok_or(Error::Invalid)?;
    graph_lock(c,&actor.tenant_id)?;
    let target = required(ticket(c,&actor.tenant_id,target_id_or_key,false)?)?;
    let source = required(ticket(c,&actor.tenant_id,source_key,false)?)?;
    let (src,dst) = (text(&source,"id")?,text(&target,"id")?);
    if src == dst { return Err(Error::Invalid); }
    let params = [Some(actor.tenant_id.as_str()),Some(src),Some(dst),Some(relation)];
    if let Some(existing) = one(c,"SELECT to_jsonb(d) FROM ticket_dependencies d WHERE tenant_id=$1 AND source_ticket_id=$2::uuid AND target_ticket_id=$3::uuid AND relation_type=$4",&params)? { return Ok(existing); }
    if kind == crate::boards::RelationType::Blocks {
        let depth = MAX_DEPTH.to_string();
        let check = required(one(c,"WITH RECURSIVE reach(id,depth) AS (SELECT $2::uuid,0 UNION SELECT d.target_ticket_id,r.depth+1 FROM reach r JOIN ticket_dependencies d ON d.source_ticket_id=r.id AND d.tenant_id=$1 AND d.relation_type='blocks' WHERE r.depth<$4::integer) SELECT jsonb_build_object('unsafe',EXISTS(SELECT 1 FROM reach WHERE id=$3::uuid OR depth=$4::integer))", &[Some(&actor.tenant_id),Some(dst),Some(src),Some(&depth)])?)?;
        if check.get("unsafe") != Some(&Value::Bool(false)) { return Err(Error::Conflict); }
    }
    let added = one(c,"WITH added AS (INSERT INTO ticket_dependencies (tenant_id,source_ticket_id,target_ticket_id,relation_type,created_by_type,created_by_id) VALUES ($1,$2::uuid,$3::uuid,$4,$5,$6) ON CONFLICT DO NOTHING RETURNING *) SELECT to_jsonb(added) FROM added", &[params[0],params[1],params[2],params[3],Some(actor.actor_type),Some(&actor.user_id)])?;
    if let Some(row) = added {
        record_event(c,actor,text(&target,"board_id")?,dst,"ticket.dependency_added",None,None,&Value::Object(row.clone()))?;
        return Ok(row);
    }
    required(one(c,"SELECT to_jsonb(d) FROM ticket_dependencies d WHERE tenant_id=$1 AND source_ticket_id=$2::uuid AND target_ticket_id=$3::uuid AND relation_type=$4",&params)?)
}
/// Remove all incoming relations from the given source, auditing only deleted rows.
/// ```no_run
/// # use codetether_api::postgres::{Session,boards::auth::Actor,tickets::deps_repo::remove_dependency};
/// # fn example(c: &mut Session, a: &Actor) {
/// let _ = remove_dependency(c,a,"ENG-2","ENG-1");
/// # }
/// ```
pub fn remove_dependency(c: &mut Session, actor: &Actor, target_id_or_key: &str, dep_id_or_key: &str) -> Result<bool, Error> {
    graph_lock(c,&actor.tenant_id)?;
    let Some(target) = ticket(c,&actor.tenant_id,target_id_or_key,false)? else { return Ok(false) };
    let Some(source) = ticket(c,&actor.tenant_id,dep_id_or_key,false)? else { return Ok(false) };
    let removed = rows(c,"WITH removed AS (DELETE FROM ticket_dependencies WHERE tenant_id=$1 AND source_ticket_id=$2::uuid AND target_ticket_id=$3::uuid RETURNING *) SELECT to_jsonb(removed) FROM removed", &[Some(&actor.tenant_id),Some(text(&source,"id")?),Some(text(&target,"id")?)])?;
    for row in &removed {
        record_event(c,actor,text(&target,"board_id")?,text(&target,"id")?,"ticket.dependency_removed",None,None,&Value::Object(row.clone()))?;
    }
    Ok(!removed.is_empty())
}