//! Durable ticket-to-task transaction helpers.
use crate::{boards::ClaimRole,conversations::access::WorkspaceBinding,execution::AgentTask,forgejo::board_correlation::branch_for_ticket,ids::Uuid,json::{self,Object,Value},postgres::{Session,boards::auth::{Actor,is_uuid},execution_claim::{Error,one},tickets::comments_repo::record_event},timestamp::Timestamp};
/// Dispatch result committed by the caller.
/// ```no_run
/// # use codetether_api::postgres::ticket_dispatch::repo::Dispatched;
/// # fn example(value: Dispatched) { let _ = value.response; }
/// ```
pub struct Dispatched { pub response:Object, pub board_id:String, pub workspace_id:String, pub task:AgentTask }
fn text<'a>(r:&'a Object,k:&str)->Result<&'a str,Error>{match r.get(k){Some(Value::String(s))=>Ok(s),_=>Err(Error::Invalid)}}
fn strval(v:Option<&Value>)->Option<&str>{match v{Some(Value::String(s))=>Some(s),_=>None}}
/// Resolve override, ticket workspace, then board workspace; absent tickets return `None`.
/// ```no_run
/// # use codetether_api::postgres::{Session,ticket_dispatch::repo::resolve_workspace_id};
/// # fn example(c:&mut Session) { let _=resolve_workspace_id(c,"tenant","ENG-1",None); }
/// ```
pub fn resolve_workspace_id(c:&mut Session,tenant:&str,key:&str,override_ws:Option<&str>)->Result<Option<String>,Error>{let r=one(c,"SELECT to_jsonb(t)||jsonb_build_object('board_workspace_id',b.workspace_id) FROM tickets t JOIN boards b ON b.id=t.board_id AND b.tenant_id=t.tenant_id WHERE t.tenant_id=$1 AND (t.id=$2::uuid OR ($2::uuid IS NULL AND t.ticket_key=upper($3)))",&[Some(tenant),is_uuid(key).then_some(key),Some(key)])?;let Some(r)=r else{return Ok(None)};Ok(Some(override_ws.or_else(||strval(r.get("workspace_id"))).or_else(||strval(r.get("board_workspace_id"))).filter(|s|!s.is_empty()).ok_or(Error::Invalid)?.into()))}
/// Lock the ticket for the remainder of the caller's dispatch transaction.
pub fn lock_for_dispatch(c: &mut Session, tenant: &str, key: &str) -> Result<Option<Object>, Error> {
    let ticket = one(c, "SELECT to_jsonb(t)||jsonb_build_object('board_forgejo_repo',b.default_forgejo_repo)
        FROM tickets t JOIN boards b ON b.id=t.board_id AND b.tenant_id=t.tenant_id
        WHERE t.tenant_id=$1 AND b.archived_at IS NULL
        AND (t.id=$2::uuid OR ($2::uuid IS NULL AND t.ticket_key=upper($3))) FOR UPDATE OF t",
        &[Some(tenant), is_uuid(key).then_some(key), Some(key)])?;
    let Some(ticket) = ticket else { return Ok(None) };
    // Check after acquiring the row lock so a waiting dispatcher sees the
    // committed task. Older tickets may also have outstanding prior epochs.
    if !matches!(ticket.get("active_task_id"), Some(Value::Null))
        || one(c, "SELECT jsonb_build_object('status',status) FROM ticket_task_links
            WHERE tenant_id=$1 AND ticket_id=$2::uuid AND status IN ('queued','running') LIMIT 1",
            &[Some(tenant), Some(text(&ticket, "id")?)])?.is_some()
    {
        return Err(Error::Conflict);
    }
    Ok(Some(ticket))
}
/// Create a pending task and ticket link in the caller-owned transaction.
/// ```no_run
/// # use codetether_api::{json::Object,postgres::{Session,boards::auth::Actor,ticket_dispatch::repo::dispatch_ticket},conversations::access::WorkspaceBinding,timestamp::Timestamp};
/// # fn example(c:&mut Session,a:&Actor,b:&Object,w:&WorkspaceBinding,n:&Timestamp) { let _=dispatch_ticket(c,a,"ENG-1",b,w,n); }
/// ```
pub fn dispatch_ticket(c:&mut Session,actor:&Actor,key:&str,body:&Object,workspace:&WorkspaceBinding,now:&Timestamp)->Result<Option<Dispatched>,Error>{
 crate::postgres::tenant_stop::admit(c,&actor.tenant_id)?;
 if body.keys().any(|k|!["workspace_id","target_agent_name","target_worker_id","model_ref","role"].contains(&k.as_str())){return Err(Error::Invalid)}
 let Some(t)=lock_for_dispatch(c,&actor.tenant_id,key)? else{return Ok(None)};
 let id=text(&t,"id")?;let board=text(&t,"board_id")?;let tkey=text(&t,"ticket_key")?;let title=text(&t,"title")?;let description=strval(t.get("description")).unwrap_or("");let priority=number(&t,"priority")?;let next=number(&t,"claim_epoch")?+1;
 let criteria=t.get("acceptance_criteria").map(json::encode).unwrap_or_else(||"[]".into());let agent=strval(body.get("target_agent_name")).or_else(||strval(t.get("target_agent_name"))).unwrap_or("build");let worker=strval(body.get("target_worker_id")).or_else(||strval(t.get("target_worker_id")));let model=strval(body.get("model_ref")).or_else(||strval(t.get("model_ref")));let role=ClaimRole::parse(strval(body.get("role")).unwrap_or("implement")).ok_or(Error::Invalid)?;let forgejo=strval(t.get("board_forgejo_repo")).filter(|v|!v.is_empty());
 let col=one(c,"SELECT to_jsonb(bc) FROM board_columns bc WHERE tenant_id=$1 AND board_id=$2::uuid AND category='in_progress' ORDER BY position LIMIT 1 FOR UPDATE",&[Some(&actor.tenant_id),Some(board)])?.ok_or(Error::Invalid)?;let col_id=text(&col,"id")?;let task_id=Uuid::generate().map_err(|_|Error::Unavailable)?.hyphenated();let branch=branch_for_ticket(tkey).ok_or(Error::Unavailable)?;let now_iso=now.isoformat();let prompt=format!("{tkey}: {title}\n\n{description}\n\nAcceptance criteria:\n{criteria}\n\nDeliver clean commits on branch {branch}. Include trailers: Ticket: {tkey} and CodeTether-Ticket-ID: {id}.");
 let mut bm=Object::from([("board_id".into(),Value::String(board.into())),("ticket_id".into(),Value::String(id.into())),("ticket_key".into(),Value::String(tkey.into())),("claim_epoch".into(),next.into()),("claim_role".into(),Value::String(role.as_str().into())),("forgejo_branch".into(),Value::String(branch.clone().into()))]);if let Some(repo)=forgejo{bm.insert("forgejo_repository".into(),Value::String(repo.into()));}let mut metadata=Object::from([("board".into(),Value::Object(bm)),("git_branch".into(),Value::String(branch.clone())),("tenant_id".into(),Value::String(actor.tenant_id.clone())),("user_id".into(),Value::String(actor.user_id.clone()))]);if !agent.is_empty()&&worker.is_none(){metadata.insert("target_agent_name".into(),Value::String(agent.into()));}if let Some(v)=worker{metadata.insert("target_worker_id".into(),Value::String(v.into()));}if let Some(v)=model{metadata.insert("model_ref".into(),Value::String(v.into()));}
 let meta=json::encode(&Value::Object(metadata));let created=one(c,include_str!("../../../sql/create_execution.sql"),&[Some(&task_id),Some(workspace.id()),Some(&actor.tenant_id),Some(title),Some(&prompt),Some(agent),Some(&priority.to_string()),Some(&meta),Some(&now_iso)])?.ok_or(Error::Unavailable)?;let task=AgentTask::from_row(&created,now).map_err(|_|Error::Unavailable)?;
 one(c,"WITH changed AS (UPDATE tickets SET claim_epoch=claim_epoch+1,active_task_id=$3,workspace_id=$4,target_agent_name=$5,target_worker_id=$6,model_ref=$7,claim_role=$8,column_id=$9::uuid,started_at=COALESCE(started_at,NOW()),version=version+1,updated_at=NOW() WHERE tenant_id=$1 AND id=$2::uuid RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(&actor.tenant_id),Some(id),Some(&task_id),Some(workspace.id()),Some(agent),worker,model,Some(role.as_str()),Some(col_id)])?.ok_or(Error::Conflict)?;
 one(c,"WITH inserted AS (INSERT INTO ticket_task_links(tenant_id,ticket_id,task_id,claim_epoch,role,agent_id,worker_id,status) VALUES($1,$2::uuid,$3,$4::bigint,$5,$6,$7,'queued') RETURNING id) SELECT to_jsonb(inserted) FROM inserted",&[Some(&actor.tenant_id),Some(id),Some(&task_id),Some(&next.to_string()),Some(role.as_str()),Some(agent),worker])?.ok_or(Error::Unavailable)?;
 let mut response=Object::from([("ticket_id".into(),Value::String(id.into())),("ticket_key".into(),Value::String(tkey.into())),("task_id".into(),Value::String(task_id.into())),("workspace_id".into(),Value::String(workspace.id().into())),("agent_name".into(),Value::String(agent.into())),("worker_id".into(),worker.map(|v|Value::String(v.into())).unwrap_or(Value::Null)),("claim_epoch".into(),next.into()),("suggested_branch".into(),Value::String(branch.clone().into()))]);if let Some(repo)=forgejo{response.insert("forgejo_repository".into(),Value::String(repo.into()));}record_event(c,actor,board,id,"ticket.dispatched",Some(next),None,&Value::Object(response.clone()))?;Ok(Some(Dispatched{response,board_id:board.into(),workspace_id:workspace.id().into(),task}))
}
fn number(r:&Object,k:&str)->Result<i64,Error>{json::encode(r.get(k).ok_or(Error::Invalid)?).parse().map_err(|_|Error::Invalid)}
