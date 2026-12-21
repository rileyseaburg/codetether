//! Atomic ticket selection and execution materialization in the caller's transaction.
//! Example: `use codetether_api::postgres::ticket_claim::claim_repo::claim_ticket;`
use super::*;
use crate::forgejo::board_correlation::branch_for_ticket;
/// Claim a specific ticket, returning `None` only when it does not exist.
/// ```no_run
/// # use codetether_api::{json::{Object,Value},postgres::{Session,boards::auth::Actor,ticket_claim::claim_repo::claim_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let b = Object::from([("worker_id".into(),Value::String("worker-1".into()))]);
/// let _ = claim_ticket(c,a,"ENG-1",&b);
/// # }
/// ```
pub fn claim_ticket(c: &mut Session, actor: &Actor, ticket_id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> {
    validate(body,"claim")?;
    let Some(id) = resolve_ticket_id(c,&actor.tenant_id,ticket_id_or_key)? else { return Ok(None) };
    claim(c,actor,&id,body,false)?.map(Some).ok_or(Error::Conflict)
}
/// Claim the highest-priority eligible unlocked ticket; an empty queue returns `None`.
/// ```no_run
/// # use codetether_api::{json::{Object,Value},postgres::{Session,boards::auth::Actor,ticket_claim::claim_repo::claim_next_ticket}};
/// # fn example(c: &mut Session, a: &Actor) {
/// let b = Object::from([("worker_id".into(),Value::String("worker-1".into()))]);
/// let _ = claim_next_ticket(c,a,"ENG",&b);
/// # }
/// ```
pub fn claim_next_ticket(c: &mut Session, actor: &Actor, board_id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> {
    claim(c,actor,board_id_or_key,body,true)
}
fn claim(c: &mut Session, actor: &Actor, key: &str, body: &Object, next: bool) -> Result<Option<Object>, Error> {
    validate(body,"claim")?;
    crate::postgres::tenant_stop::admit(c, &actor.tenant_id)?;
    if key.is_empty() || key.len()>1024 || key.contains('\0') { return Err(Error::Invalid); }
    let role = ClaimRole::parse(optional(body,"role")?.unwrap_or("implement")).ok_or(Error::Invalid)?;
    let categories = ["backlog","ready","in_review","changes_requested"].into_iter()
        .filter(|s| WorkflowCategory::parse(s).is_some_and(|v| v.is_claimable_for(role))).map(|s| Value::String(s.into())).collect();
    let categories = json::encode(&Value::Array(categories)); let input = json::encode(&Value::Object(body.clone()));
    let Some(old) = one(c,r#"SELECT to_jsonb(t)||jsonb_build_object('default_lease_seconds',b.default_lease_seconds) FROM tickets t
JOIN boards b ON b.id=t.board_id AND b.tenant_id=t.tenant_id JOIN board_columns col ON col.id=t.column_id AND col.board_id=t.board_id AND col.tenant_id=t.tenant_id
WHERE t.tenant_id=$1 AND b.archived_at IS NULL AND (($4::boolean AND (b.id=$3::uuid OR ($3::uuid IS NULL AND b.key=upper($2)))) OR (NOT $4::boolean AND t.id=$3::uuid))
AND col.category IN (SELECT jsonb_array_elements_text($6::jsonb)) AND (t.claimed_by_worker_id IS NULL OR t.claim_lease_expires_at<=NOW()) AND t.claim_attempts<b.max_claim_attempts
AND NOT EXISTS (SELECT 1 FROM ticket_task_links l WHERE l.tenant_id=t.tenant_id AND l.ticket_id=t.id
    AND (l.status='queued' OR (l.status='running' AND (l.task_id IS DISTINCT FROM t.active_task_id
        OR l.claim_epoch<>t.claim_epoch OR t.claim_lease_expires_at IS NULL OR t.claim_lease_expires_at>NOW()))))
AND NOT EXISTS (SELECT 1 FROM ticket_dependencies d JOIN tickets src ON src.id=d.source_ticket_id AND src.tenant_id=d.tenant_id JOIN board_columns sc ON sc.id=src.column_id AND sc.tenant_id=src.tenant_id AND sc.board_id=src.board_id WHERE d.tenant_id=t.tenant_id AND d.target_ticket_id=t.id AND d.relation_type='blocks' AND sc.category NOT IN ('done','cancelled'))
AND (t.target_agent_name IS NULL OR t.target_agent_name=$5::jsonb->>'agent_name') AND (t.target_worker_id IS NULL OR t.target_worker_id=$5::jsonb->>'worker_id')
AND COALESCE($5::jsonb->'capabilities','[]'::jsonb) @> t.required_capabilities AND (t.model_ref IS NULL OR COALESCE($5::jsonb->'models_supported','[]'::jsonb) ? t.model_ref)
ORDER BY t.priority,t.rank,t.created_at,t.id LIMIT 1 FOR UPDATE OF t SKIP LOCKED"#,
        &[Some(&actor.tenant_id),Some(key),is_uuid(key).then_some(key),Some(if next {"true"} else {"false"}),Some(&input),Some(&categories)])? else { return Ok(None) };
    let id = text(&old,"id")?; let board = text(&old,"board_id")?;
    let dest = if matches!(role,ClaimRole::Review|ClaimRole::Verify) { text(&old,"column_id")?.to_owned() } else { destination(c,actor,board,"in_progress",id)? };
    let seconds = lease(body,integer(&old,"default_lease_seconds")?)?.to_string();
    super::lease_repo::finish_run(c,actor,&old,"cancelled")?;
    let claimed = one(c,"WITH changed AS (UPDATE tickets SET claim_epoch=claim_epoch+1,claim_attempts=claim_attempts+1,claimed_by_worker_id=$3,claimed_by_agent_id=$4,claim_role=$5,claim_lease_expires_at=NOW()+$6::integer*INTERVAL '1 second',column_id=$7::uuid,started_at=COALESCE(started_at,NOW()),version=version+1,updated_at=NOW() WHERE tenant_id=$1 AND id=$2::uuid RETURNING *) SELECT to_jsonb(changed) FROM changed",
        &[Some(&actor.tenant_id),Some(id),Some(text(body,"worker_id")?),Some(&actor.user_id),Some(role.as_str()),Some(&seconds),Some(&dest)])?.ok_or(Error::Conflict)?;
    let branch = branch_for_ticket(text(&claimed,"ticket_key")?).ok_or(Error::Unavailable)?;
    // This crate's OS-backed UUID-v4 API is generate/hyphenated, not v4/to_string.
    let task = Uuid::generate().map_err(|_| Error::Unavailable)?.hyphenated(); let run = Uuid::generate().map_err(|_| Error::Unavailable)?.hyphenated();
    let result = one(c,r#"WITH source AS (SELECT * FROM tickets WHERE tenant_id=$1 AND id=$2::uuid),
new_task AS (INSERT INTO tasks(id,tenant_id,workspace_id,title,prompt,agent_type,priority,model,metadata,status,worker_id,started_at,created_at,updated_at)
SELECT $3,tenant_id,workspace_id,title,description||E'\nAcceptance criteria: '||acceptance_criteria::text,'general',priority,model_ref,
jsonb_build_object('board',jsonb_build_object('board_id',board_id,'ticket_id',id,'ticket_key',ticket_key,'claim_epoch',claim_epoch,'claim_role',claim_role,'forgejo_branch',$5::text),'target_agent_name',target_agent_name,'required_capabilities',required_capabilities,'model_ref',model_ref,'preferred_session_id',preferred_session_id),
'running',claimed_by_worker_id,NOW(),NOW(),NOW() FROM source RETURNING id),
new_run AS (INSERT INTO task_runs(id,task_id,tenant_id,status,priority,lease_owner,lease_expires_at,attempts,started_at,created_at,updated_at,target_agent_name,required_capabilities,model_ref)
SELECT $4,nt.id,s.tenant_id,'running',s.priority,s.claimed_by_worker_id,s.claim_lease_expires_at,1,NOW(),NOW(),NOW(),s.target_agent_name,s.required_capabilities,s.model_ref FROM source s CROSS JOIN new_task nt RETURNING id,task_id),
linked AS (INSERT INTO ticket_task_links(tenant_id,ticket_id,task_id,run_id,claim_epoch,role,agent_id,worker_id,status)
SELECT s.tenant_id,s.id,r.task_id,r.id,s.claim_epoch,s.claim_role,s.claimed_by_agent_id,s.claimed_by_worker_id,'running' FROM source s CROSS JOIN new_run r RETURNING task_id,run_id),
active AS (UPDATE tickets t SET active_task_id=l.task_id FROM linked l WHERE t.tenant_id=$1 AND t.id=$2::uuid RETURNING t.*)
SELECT jsonb_build_object('ticket_id',a.id,'ticket_key',a.ticket_key,'claim_epoch',a.claim_epoch,'claim_role',a.claim_role,'lease_expires_at',a.claim_lease_expires_at,'task_id',l.task_id,'run_id',l.run_id,'suggested_branch',$5::text) FROM active a CROSS JOIN linked l"#,
        &[Some(&actor.tenant_id),Some(id),Some(&task),Some(&run),Some(&branch)])?.ok_or(Error::Unavailable)?;
    record_event(c,actor,board,id,"ticket.claimed",Some(integer(&claimed,"claim_epoch")?),None,&Value::Object(result.clone()))?;
    Ok(Some(result))
}
