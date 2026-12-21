//! Epoch-fenced lease changes; all effects stay in the caller's transaction.
//! Example: `use codetether_api::postgres::ticket_claim::lease_repo::heartbeat_ticket;`
use super::*;
/// Renew the ticket and its linked run only for the current worker and epoch.
/// ```no_run
/// # use codetether_api::{json::{self,Value},postgres::{Session,boards::auth::Actor,ticket_claim::lease_repo::heartbeat_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let Value::Object(b) = json::parse(r#"{"worker_id":"w","claim_epoch":1}"#).unwrap() else { return };
/// let _ = heartbeat_ticket(c,a,"ENG-1",&b);
/// # }
/// ```
pub fn heartbeat_ticket(c: &mut Session, actor: &Actor, id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> {
    validate(body,"heartbeat")?;
    crate::postgres::tenant_stop::admit(c, &actor.tenant_id)?;
    let Some(old) = locked(c,actor,id_or_key,body)? else { return Ok(None) };
    let seconds = lease(body,integer(&old,"default_lease_seconds")?)?.to_string(); let epoch = integer(body,"claim_epoch")?.to_string();
    let updated = one(c,"WITH renewed AS (UPDATE tickets SET claim_lease_expires_at=NOW()+$5::integer*INTERVAL '1 second',updated_at=NOW() WHERE tenant_id=$1 AND id=$2::uuid AND claim_epoch=$3::bigint AND claimed_by_worker_id=$4 AND claim_lease_expires_at>NOW() RETURNING *) SELECT to_jsonb(renewed) FROM renewed", &[Some(&actor.tenant_id),Some(text(&old,"id")?),Some(&epoch),Some(text(body,"worker_id")?),Some(&seconds)])?.ok_or(Error::Conflict)?;
    let run = one(c,"WITH renewed AS (UPDATE task_runs r SET lease_expires_at=$5::timestamptz,updated_at=NOW() FROM ticket_task_links l WHERE r.tenant_id=$1 AND l.tenant_id=$1 AND l.ticket_id=$2::uuid AND l.claim_epoch=$3::bigint AND l.task_id=$4 AND r.task_id=l.task_id AND r.id=l.run_id AND r.lease_owner=$6 AND r.status='running' RETURNING r.id) SELECT jsonb_build_object('n',count(*)) FROM renewed", &[Some(&actor.tenant_id),Some(text(&old,"id")?),Some(&epoch),Some(text(&old,"active_task_id")?),Some(text(&updated,"claim_lease_expires_at")?),Some(text(body,"worker_id")?)])?.ok_or(Error::Unavailable)?;
    if integer(&run,"n")?!=1 { return Err(Error::Conflict); }
    Ok(Some(updated))
}
/// Release current work to ready or blocked; stale epochs conflict.
/// ```no_run
/// # use codetether_api::{json::{self,Value},postgres::{Session,boards::auth::Actor,ticket_claim::lease_repo::release_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let Value::Object(b) = json::parse(r#"{"claim_epoch":1,"to_category":"ready"}"#).unwrap() else { return };
/// let _ = release_ticket(c,a,"ENG-1",&b);
/// # }
/// ```
pub fn release_ticket(c: &mut Session, actor: &Actor, id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> { move_claim(c,actor,id_or_key,body,false) }
/// Hand off current work, persisting routing, summary comment and audit event.
/// ```no_run
/// # use codetether_api::{json::{self,Value},postgres::{Session,boards::auth::Actor,ticket_claim::lease_repo::handoff_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let Value::Object(b) = json::parse(r#"{"claim_epoch":1,"to_category":"in_review","summary":"Ready for review"}"#).unwrap() else { return };
/// let _ = handoff_ticket(c,a,"ENG-1",&b);
/// # }
/// ```
pub fn handoff_ticket(c: &mut Session, actor: &Actor, id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> { move_claim(c,actor,id_or_key,body,true) }
fn locked(c: &mut Session, actor: &Actor, key: &str, body: &Object) -> Result<Option<Object>, Error> {
    let Some(id) = resolve_ticket_id(c,&actor.tenant_id,key)? else { return Ok(None) };
    let row = one(c,"SELECT to_jsonb(t)||jsonb_build_object('default_lease_seconds',b.default_lease_seconds) FROM tickets t JOIN boards b ON b.tenant_id=t.tenant_id AND b.id=t.board_id WHERE t.tenant_id=$1 AND t.id=$2::uuid FOR UPDATE OF t", &[Some(&actor.tenant_id),Some(&id)])?;
    if let Some(r) = &row {
        if integer(r,"claim_epoch")?!=integer(body,"claim_epoch")? || !matches!(r.get("claimed_by_worker_id"),Some(Value::String(_))) || !matches!(r.get("active_task_id"),Some(Value::String(_))) { return Err(Error::Conflict); }
    }
    Ok(row)
}
fn move_claim(c: &mut Session, actor: &Actor, key: &str, body: &Object, handoff: bool) -> Result<Option<Object>, Error> {
    validate(body,if handoff {"handoff"} else {"release"})?;
    let Some(old) = locked(c,actor,key,body)? else { return Ok(None) };
    let id = text(&old,"id")?; let board = text(&old,"board_id")?; let epoch = integer(body,"claim_epoch")?;
    let dest = destination(c,actor,board,text(body,"to_category")?,id)?;
    finish_run(c,actor,&old,if handoff {"completed"} else {"cancelled"})?;
    let input = json::encode(&Value::Object(body.clone()));
    let updated = one(c,"WITH input AS (SELECT $5::jsonb j), changed AS (UPDATE tickets t SET column_id=$4::uuid,claimed_by_worker_id=NULL,claimed_by_agent_id=NULL,claim_role=NULL,claim_lease_expires_at=NULL,active_task_id=NULL,target_agent_name=CASE WHEN j?'target_agent_name' THEN j->>'target_agent_name' ELSE t.target_agent_name END,required_capabilities=CASE WHEN j?'required_capabilities' THEN j->'required_capabilities' ELSE t.required_capabilities END,preferred_session_id=CASE WHEN j?'preferred_session_id' THEN j->>'preferred_session_id' ELSE t.preferred_session_id END,blocked_reason=CASE WHEN j->>'to_category'='blocked' THEN j->>'reason' ELSE NULL END,version=t.version+1,updated_at=NOW() FROM input WHERE t.tenant_id=$1 AND t.id=$2::uuid AND t.claim_epoch=$3::bigint AND t.claimed_by_worker_id IS NOT NULL RETURNING t.*) SELECT to_jsonb(changed) FROM changed", &[Some(&actor.tenant_id),Some(id),Some(&epoch.to_string()),Some(&dest),Some(&input)])?.ok_or(Error::Conflict)?;
    if handoff {
        let comment = Object::from([("body".into(),Value::String(text(body,"summary")?.into())),("comment_kind".into(),Value::String("handoff".into())),("structured_payload".into(),Value::Object(body.clone()))]);
        add_comment(c,actor,id,&comment)?.ok_or(Error::Unavailable)?;
    }
    record_event(c,actor,board,id,if handoff {"ticket.handed_off"} else {"ticket.released"},Some(epoch),None,&Value::Object(body.clone()))?;
    Ok(Some(updated))
}
/// Retire only the execution linked to this ticket epoch; e.g. `finish_run(c,a,&old,"cancelled")?`.
pub(super) fn finish_run(c: &mut Session, actor: &Actor, old: &Object, status: &str) -> Result<(), Error> {
    let Some(Value::String(task)) = old.get("active_task_id") else { return Ok(()) };
    one(c,r#"WITH ended AS (UPDATE task_runs r SET status=$5,lease_owner=NULL,lease_expires_at=NULL,completed_at=NOW(),updated_at=NOW()
FROM ticket_task_links l WHERE r.tenant_id=$1 AND l.tenant_id=$1 AND l.ticket_id=$2::uuid AND l.task_id=$3 AND l.claim_epoch=$4::bigint AND r.id=l.run_id AND r.task_id=l.task_id AND r.status IN ('queued','running') RETURNING r.task_id),
tasks_ended AS (UPDATE tasks SET status=$5,worker_id=NULL,completed_at=NOW(),updated_at=NOW() WHERE tenant_id=$1 AND id=$3 AND id IN (SELECT task_id FROM ended) RETURNING id),
links_ended AS (UPDATE ticket_task_links SET status=$5,completed_at=NOW() WHERE tenant_id=$1 AND ticket_id=$2::uuid AND task_id=$3 AND claim_epoch=$4::bigint RETURNING id)
SELECT jsonb_build_object('runs',(SELECT count(*) FROM ended),'tasks',(SELECT count(*) FROM tasks_ended),'links',(SELECT count(*) FROM links_ended))"#,
        &[Some(&actor.tenant_id),Some(text(old,"id")?),Some(task),Some(&integer(old,"claim_epoch")?.to_string()),Some(status)])?.ok_or(Error::Unavailable)?;
    Ok(())
}
