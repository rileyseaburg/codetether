//! Atomic ticket creation in a caller-owned tenant transaction.
//! Example: `use codetether_api::postgres::tickets::create_repo::create_ticket;`
use super::*;
use crate::boards::{guardrails::{validate_spawn, validate_acceptance_criteria, BoardLimits}, keys::format_ticket_key, TicketType};
/// Create a ticket, or return an idempotent replay without consuming a number.
/// ```no_run
/// # use codetether_api::{json::{Object,Value},postgres::{Session,boards::auth::Actor,tickets::create_repo::create_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let body = Object::from([("title".into(),Value::String("Fix build".into()))]);
/// let _ = create_ticket(c,a,"ENG",&body);
/// # }
/// ```
pub fn create_ticket(c: &mut Session, actor: &Actor, board_id_or_key: &str, body: &Object) -> Result<(Object,bool),Error> {
    super::deps_repo::graph_lock(c,&actor.tenant_id)?;
    let b = required(board(c,&actor.tenant_id,board_id_or_key,true)?)?;
    let bid = text(&b,"id")?;
    let idem = optional_text(body,"idempotency_key")?;
    if let Some(key) = idem {
        if let Some(existing) = one(c,"SELECT to_jsonb(t) FROM tickets t WHERE tenant_id=$1 AND board_id=$2::uuid AND idempotency_key=$3", &[Some(&actor.tenant_id),Some(bid),Some(key)])? { return Ok((existing,false)); }
    }
    let allowed = ["title","description","ticket_type","priority","acceptance_criteria","parent_ticket_id","column_slug","idempotency_key","blocked_by","rank","labels","target_agent_name","target_worker_id","required_capabilities","model_ref","blocked_reason","workspace_id"];
    if body.keys().any(|k| !allowed.contains(&k.as_str())) { return Err(Error::Invalid); }
    text(body,"title")?;
    validate_content(body)?;
    let kind = if body.contains_key("ticket_type") { text(body,"ticket_type")? } else { "task" };
    TicketType::parse(kind).ok_or(Error::Invalid)?;
    validate_acceptance_criteria(&strings(body,"acceptance_criteria")?).map_err(|_| Error::Invalid)?;
    let blockers = strings(body,"blocked_by")?;
    let parent = match optional_text(body,"parent_ticket_id")? {
        Some(id) => Some(required(ticket(c,&actor.tenant_id,id,true)?)?), None => None,
    };
    let mut depth = 0;
    if let Some(p) = &parent {
        if text(p,"board_id")? != bid { return Err(Error::Invalid); }
        let count = required(one(c,"SELECT jsonb_build_object('n',count(*)) FROM tickets WHERE tenant_id=$1 AND parent_ticket_id=$2::uuid", &[Some(&actor.tenant_id),Some(text(p,"id")?)])?)?;
        let limits = BoardLimits { max_spawn_depth: u32::try_from(integer(&b,"max_spawn_depth")?).map_err(|_| Error::Invalid)?, max_children_per_ticket: u32::try_from(integer(&b,"max_children_per_ticket")?).map_err(|_| Error::Invalid)? };
        depth = validate_spawn(Some(u32::try_from(integer(p,"spawn_depth")?).map_err(|_| Error::Invalid)?),u32::try_from(integer(&count,"n")?).map_err(|_| Error::Invalid)?,limits).map_err(|_| Error::Conflict)?;
    }
    let slug = optional_text(body,"column_slug")?;
    let column = required(one(c,"SELECT to_jsonb(bc) FROM board_columns bc WHERE tenant_id=$1 AND board_id=$2::uuid AND (($3::text IS NOT NULL AND slug=$3) OR ($3::text IS NULL AND is_default_entry)) ORDER BY position,id LIMIT 1 FOR UPDATE", &[Some(&actor.tenant_id),Some(bid),slug])?)?;
    if let Some(Value::Number(_)) = column.get("wip_limit") {
        let count = required(one(c,"SELECT jsonb_build_object('n',count(*)) FROM tickets WHERE tenant_id=$1 AND column_id=$2::uuid", &[Some(&actor.tenant_id),Some(text(&column,"id")?)])?)?;
        if integer(&count,"n")? >= integer(&column,"wip_limit")? { return Err(Error::Conflict); }
    }
    let seq = required(one(c,"WITH updated AS (UPDATE boards SET ticket_seq=ticket_seq+1,updated_at=now() WHERE tenant_id=$1 AND id=$2::uuid RETURNING ticket_seq) SELECT to_jsonb(updated) FROM updated", &[Some(&actor.tenant_id),Some(bid)])?)?;
    let number = integer(&seq,"ticket_seq")?;
    let key = format_ticket_key(text(&b,"key")?,u64::try_from(number).map_err(|_| Error::Invalid)?).ok_or(Error::Invalid)?;
    let encoded = json::encode(&Value::Object(body.clone()));
    let depth = depth.to_string(); let number = number.to_string();
    let pid = parent.as_ref().map(|p| text(p,"id")).transpose()?;
    let root = match &parent { Some(p) => Some(optional_text(p,"root_ticket_id")?.unwrap_or(text(p,"id")?)), None => None };
    let created = required(one(c,"WITH input AS (SELECT $11::jsonb j), inserted AS (INSERT INTO tickets (tenant_id,board_id,column_id,workspace_id,ticket_number,ticket_key,parent_ticket_id,root_ticket_id,spawn_depth,ticket_type,title,description,acceptance_criteria,priority,rank,labels,target_agent_name,required_capabilities,model_ref,blocked_reason,idempotency_key,created_by_type,created_by_id) SELECT $1,$2::uuid,$3::uuid,COALESCE(j->>'workspace_id', b.workspace_id),$4::bigint,$5,$6::uuid,$7::uuid,$8::integer,$9,j->>'title',COALESCE(j->>'description',''),COALESCE(j->'acceptance_criteria','[]'::jsonb),COALESCE((j->>'priority')::integer,2),COALESCE((j->>'rank')::double precision,1000),ARRAY(SELECT jsonb_array_elements_text(COALESCE(j->'labels','[]'::jsonb))),j->>'target_agent_name',COALESCE(j->'required_capabilities','[]'::jsonb),j->>'model_ref',j->>'blocked_reason',$10,$12,$13 FROM input,boards b WHERE b.tenant_id=$1 AND b.id=$2::uuid RETURNING *) SELECT to_jsonb(inserted) FROM inserted", &[Some(&actor.tenant_id),Some(bid),Some(text(&column,"id")?),Some(&number),Some(&key),pid,root,Some(&depth),Some(kind),idem,Some(&encoded),Some(actor.actor_type),Some(&actor.user_id)])?)?;
    for source in blockers {
        let edge = Object::from([("source_ticket".into(),Value::String(source)),("relation_type".into(),Value::String("blocks".into()))]);
        super::deps_repo::add_dependency(c,actor,text(&created,"id")?,&edge)?;
    }
    super::comments_repo::record_event(c,actor,bid,text(&created,"id")?,"ticket.created",None,None,&Value::Object(created.clone()))?;
    Ok((created,true))
}