//! Versioned ticket edits and serialized workflow moves in the caller's transaction.
//! Example: `use codetether_api::postgres::tickets::mutate_repo::patch_ticket;`
use super::*;
use crate::boards::{WorkflowCategory as C, transitions::{TransitionInput, validate_transition}};
use super::comments_repo::record_event;
/// Edit only mutable fields, requiring the current positive integer version.
/// ```no_run
/// # use codetether_api::{json::{self,Value},postgres::{Session,boards::auth::Actor,tickets::mutate_repo::patch_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let Value::Object(body) = json::parse(r#"{"version":1,"title":"Fixed"}"#).unwrap() else { return };
/// let _ = patch_ticket(c,a,"ENG-1",&body);
/// # }
/// ```
pub fn patch_ticket(c: &mut Session, actor: &Actor, id_or_key: &str, body: &Object) -> Result<Option<Object>,Error> {
    if body.keys().any(|k| !["version","title","description","priority","rank","labels","target_agent_name","target_worker_id","workspace_id","required_capabilities","model_ref","blocked_reason"].contains(&k.as_str())) || body.len()<2 { return Err(Error::Invalid); }
    let version = integer(body,"version")?; if version<=0 { return Err(Error::Invalid); }
    validate_content(body)?;
    let Some(old) = ticket(c,&actor.tenant_id,id_or_key,true)? else { return Ok(None) };
    if integer(&old,"version")? != version { return Err(Error::Conflict); }
    let payload = json::encode(&Value::Object(body.clone())); let version = version.to_string();
    let updated = one(c,"WITH input AS (SELECT $4::jsonb j), changed AS (UPDATE tickets t SET title=CASE WHEN j?'title' THEN j->>'title' ELSE t.title END,description=CASE WHEN j?'description' THEN j->>'description' ELSE t.description END,priority=CASE WHEN j?'priority' THEN (j->>'priority')::integer ELSE t.priority END,rank=CASE WHEN j?'rank' THEN (j->>'rank')::double precision ELSE t.rank END,labels=CASE WHEN j?'labels' THEN ARRAY(SELECT jsonb_array_elements_text(j->'labels')) ELSE t.labels END,target_agent_name=CASE WHEN j?'target_agent_name' THEN j->>'target_agent_name' ELSE t.target_agent_name END,target_worker_id=CASE WHEN j?'target_worker_id' THEN j->>'target_worker_id' ELSE t.target_worker_id END,workspace_id=CASE WHEN j?'workspace_id' THEN j->>'workspace_id' ELSE t.workspace_id END,required_capabilities=CASE WHEN j?'required_capabilities' THEN j->'required_capabilities' ELSE t.required_capabilities END,model_ref=CASE WHEN j?'model_ref' THEN j->>'model_ref' ELSE t.model_ref END,blocked_reason=CASE WHEN j?'blocked_reason' THEN j->>'blocked_reason' ELSE t.blocked_reason END,version=t.version+1,updated_at=now() FROM input WHERE t.tenant_id=$1 AND t.id=$2::uuid AND t.version=$3::bigint RETURNING t.*) SELECT to_jsonb(changed) FROM changed", &[Some(&actor.tenant_id),Some(text(&old,"id")?),Some(&version),Some(&payload)])?.ok_or(Error::Conflict)?;
    record_event(c,actor,text(&updated,"board_id")?,text(&updated,"id")?,"ticket.updated",None,None,&Value::Object(updated.clone()))?;
    Ok(Some(updated))
}
/// Move a ticket after checking blockers, capacity and an optional claim epoch.
/// ```no_run
/// # use codetether_api::{json::{Object,Value},postgres::{Session,boards::auth::Actor,tickets::mutate_repo::transition_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let body = Object::from([("column_slug".into(),Value::String("ready".into()))]);
/// let _ = transition_ticket(c,a,"ENG-1",&body);
/// # }
/// ```
pub fn transition_ticket(c: &mut Session, actor: &Actor, id_or_key: &str, body: &Object) -> Result<Option<Object>,Error> {
    if body.keys().any(|k| !["column_slug","to_column","claim_epoch","reason","allow_override"].contains(&k.as_str())) { return Err(Error::Invalid); }
    let slug = match (body.contains_key("column_slug"), body.contains_key("to_column")) {
        (true, true) => { let slug = text(body,"column_slug")?; if slug != text(body,"to_column")? { return Err(Error::Invalid); } slug }
        (true, false) => text(body,"column_slug")?,
        (false, true) => text(body,"to_column")?,
        (false, false) => return Err(Error::Invalid),
    };
    let allow_override = match body.get("allow_override") { None => false, Some(Value::Bool(value)) => *value, _ => return Err(Error::Invalid) };
    if !crate::boards::keys::validate_slug(slug) { return Err(Error::Invalid); }
    super::deps_repo::graph_lock(c,&actor.tenant_id)?;
    let Some(old) = ticket(c,&actor.tenant_id,id_or_key,true)? else { return Ok(None) };
    let epoch = if body.contains_key("claim_epoch") { let n = integer(body,"claim_epoch")?; if n<0 { return Err(Error::Invalid); } if n!=integer(&old,"claim_epoch")? { return Err(Error::Conflict); } Some(n) } else { None };
    let dest = required(one(c,"SELECT to_jsonb(col) FROM board_columns col WHERE tenant_id=$1 AND board_id=$2::uuid AND slug=$3 FOR UPDATE", &[Some(&actor.tenant_id),Some(text(&old,"board_id")?),Some(slug)])?)?;
    let source = required(one(c,"SELECT to_jsonb(col) FROM board_columns col WHERE tenant_id=$1 AND board_id=$2::uuid AND id=$3::uuid", &[Some(&actor.tenant_id),Some(text(&old,"board_id")?),Some(text(&old,"column_id")?)])?)?;
    let counts = required(one(c,"SELECT jsonb_build_object('blockers',(SELECT count(*) FROM ticket_dependencies d JOIN tickets src ON src.tenant_id=d.tenant_id AND src.id=d.source_ticket_id JOIN board_columns col ON col.tenant_id=src.tenant_id AND col.board_id=src.board_id AND col.id=src.column_id WHERE d.tenant_id=$1 AND d.target_ticket_id=$2::uuid AND d.relation_type='blocks' AND col.category NOT IN ('done','cancelled')),'occupancy',(SELECT count(*) FROM tickets WHERE tenant_id=$1 AND column_id=$3::uuid AND id<>$2::uuid))", &[Some(&actor.tenant_id),Some(text(&old,"id")?),Some(text(&dest,"id")?)])?)?;
    let from = C::parse(text(&source,"category")?).ok_or(Error::Invalid)?;
    let to = C::parse(text(&dest,"category")?).ok_or(Error::Invalid)?;
    let count = |key| usize::try_from(integer(&counts,key)?).map_err(|_| Error::Invalid);
    let limit = match dest.get("wip_limit") { None | Some(Value::Null) => None, _ => Some(usize::try_from(integer(&dest,"wip_limit")?).map_err(|_| Error::Invalid)?) };
    let occupancy = count("occupancy")?;
    validate_transition(TransitionInput { from,to,open_blockers:count("blockers")?,dest_count:occupancy,dest_wip_limit:limit,allow_override }).map_err(|_| Error::Conflict)?;
    if text(&old,"column_id")? != text(&dest,"id")? && limit.is_some_and(|n| occupancy>=n) { return Err(Error::Conflict); }
    let changed = required(one(c,"WITH changed AS (UPDATE tickets SET column_id=$3::uuid,version=version+1,updated_at=now(),started_at=CASE WHEN $4='in_progress' THEN COALESCE(started_at,now()) ELSE started_at END,completed_at=CASE WHEN $4 IN ('done','cancelled') THEN COALESCE(completed_at,now()) ELSE NULL END WHERE tenant_id=$1 AND id=$2::uuid RETURNING *) SELECT to_jsonb(changed) FROM changed", &[Some(&actor.tenant_id),Some(text(&old,"id")?),Some(text(&dest,"id")?),Some(text(&dest,"category")?)])?)?;
    record_event(c,actor,text(&changed,"board_id")?,text(&changed,"id")?,"ticket.transitioned",epoch,None,&Value::Object(changed.clone()))?;
    if matches!(to,C::Done|C::Cancelled) { crate::postgres::board_reaper::unblocker::unblock_dependents(c,actor,text(&changed,"id")?)?; }
    Ok(Some(changed))
}