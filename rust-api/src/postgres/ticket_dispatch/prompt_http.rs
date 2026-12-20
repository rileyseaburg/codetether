//! One-prompt board ticket creation and dispatch endpoint.
use crate::{
 conversations::{access::authorize_workspace,resume_notify::{Notifier,ProfileLookup,OwnershipLookup}}, execution::store::Publisher,
 http::{Request,Response}, json::{Object,Value}, policy::access::IdentityVerifier,
 postgres::{self,boards::{self,auth},execution_claim::{Error,command},execution_rest::{failure,no_store},loop_http::Services},
 timestamp::Timestamp,
};
/// Match exactly `/v1/boards/<key>/prompt`; example: `assert_eq!(parse_route("/v1/boards/ENG/prompt").as_deref(),Some("ENG"));`.
pub fn parse_route(path:&str)->Option<String>{let p:Vec<_>=path.split('/').collect();match p.as_slice(){["","v1","boards",k,"prompt"]if !k.is_empty()&&!matches!(*k,"."|"..")&&!k.chars().any(|c|c.is_whitespace()||c.is_control()||matches!(c,'%'|'?'))=>Some((*k).into()),_=>None}}
/// Whether this exact prompt route matches; example: `assert!(recognizes("/v1/boards/ENG/prompt"));`.
pub fn recognizes(path:&str)->bool{parse_route(path).is_some()}
/// Create and dispatch one board ticket; example: `use codetether_api::postgres::ticket_dispatch::prompt_http::handle;`.
/// ```no_run
/// # use codetether_api::{http::{Request,Response},policy::access::IdentityVerifier,postgres::ticket_dispatch::{http::DispatchServices,prompt_http::handle},timestamp::Timestamp};
/// # fn example<P: codetether_api::execution::store::Publisher>(r:&Request,i:&impl IdentityVerifier,s:DispatchServices<'_,P>,n:&Timestamp)->Response { handle(r,i,s,n) }
/// ```
pub fn handle<P:Publisher>(r:&Request,i:&impl IdentityVerifier,s:super::http::DispatchServices<'_,P>,now:&Timestamp)->Response{
 if !boards::enabled(){return failure(404,"boards_disabled")}if r.method!="POST"{let mut x=failure(405,"method_not_allowed");x.headers.push(("Allow".into(),"POST".into()));return x}if r.target.contains('?'){return failure(422,"invalid_ticket_request")}
 let Some(key)=parse_route(r.path())else{return failure(404,"board_not_found")};
 if r.body.len()>65536{return failure(422,"invalid_ticket_request")}let base=Services{database:s.database,opa:s.opa,roles:s.roles};
 let actor=match auth::authorize(i,&base,"tickets:write","board",&key){Ok(a)=>a,Err(_)=>return failure(403,"forbidden")};let body=match auth::parse_json_object(r,65536){Ok(b)=>b,Err(_)=>return failure(422,"invalid_ticket_request")};
 let allowed=["prompt","title","workspace_id","target_agent_name","target_worker_id","model_ref","priority","acceptance_criteria"];
 if body.keys().any(|k|!allowed.contains(&k.as_str())){return failure(422,"invalid_ticket_request")}
 let Some(Value::String(prompt))=body.get("prompt")else{return failure(422,"invalid_ticket_request")};if prompt.trim().is_empty()||prompt.chars().count()>32768||prompt.contains('\0'){return failure(422,"invalid_ticket_request")}
 let title=body.get("title").and_then(|v|if let Value::String(s)=v{Some(s.trim())}else{None}).filter(|s|!s.is_empty()).map(str::to_owned).unwrap_or_else(||prompt.lines().find(|l|!l.trim().is_empty()).unwrap_or("").chars().take(120).collect());
 let reads=match postgres::conversations::Database::from_config(s.database){Ok(d)=>d,Err(_)=>return failure(503,"workspace_unavailable")};let mut q=match auth::open_tenant_tx(&base,&actor.tenant_id){Ok(c)=>c,Err(_)=>return failure(503,"workspace_unavailable")};
 let board=boards::repo::get_board(&mut q,&actor.tenant_id,&key);let _=command(&mut q,"ROLLBACK",postgres::Transaction::Idle);let board=match board{Ok(Some(b))=>b,Ok(None)=>return failure(404,"board_not_found"),Err(_)=>return failure(422,"invalid_ticket_request")};
 let override_ws=match body.get("workspace_id"){Some(Value::String(s))if !s.is_empty()=>Some(s.clone()),Some(_)=>return failure(422,"invalid_ticket_request"),None=>None};let ws=override_ws.or_else(||board.get("workspace_id").and_then(|v|if let Value::String(s)=v{Some(s.clone())}else{None})).filter(|s|!s.is_empty());let Some(ws)=ws else{return failure(422,"workspace_required")};
 let workspace=match authorize_workspace(&ws,i,&reads,s.opa,s.roles){Ok(w)=>w,Err(_)=>return failure(403,"forbidden")};let mut c=match auth::open_tenant_tx(&base,&actor.tenant_id){Ok(c)=>c,Err(_)=>return failure(503,"ticket_unavailable")};
 let result=(||{let mut ticket=Object::from([("title".into(),Value::String(title)),("description".into(),Value::String(prompt.clone())),("column_slug".into(),Value::String("ready".into())),("workspace_id".into(),Value::String(ws.clone())),("target_agent_name".into(),body.get("target_agent_name").cloned().unwrap_or(Value::String("coder".into())))]);
 for k in ["target_worker_id","model_ref","priority","acceptance_criteria"]{if let Some(v)=body.get(k){ticket.insert(k.into(),v.clone());}}let(created,_)=postgres::tickets::create_repo::create_ticket(&mut c,&actor,&key,&ticket)?;let id=match created.get("id"){Some(Value::String(x))=>x.clone(),_=>return Err(Error::Invalid)};
 let mut dispatch=Object::from([("workspace_id".into(),Value::String(ws.clone())),("target_agent_name".into(),ticket.get("target_agent_name").cloned().unwrap_or(Value::String("coder".into())))]);
 match body.get("target_worker_id"){Some(Value::String(v))if !v.trim().is_empty()=>{dispatch.insert("target_worker_id".into(),Value::String(v.clone()));},Some(Value::Null)|None=>{},Some(_)=>return Err(Error::Invalid)}
 if let Some(Value::String(v))=body.get("model_ref"){if !v.trim().is_empty(){dispatch.insert("model_ref".into(),Value::String(v.clone()));}}
 let mut d=super::repo::dispatch_ticket(&mut c,&actor,&id,&dispatch,&workspace,now)?.ok_or(Error::Invalid)?;
 let again=auth::authorize(i,&base,"tickets:write","board",&key).map_err(|_|Error::Forbidden)?;if again.tenant_id!=actor.tenant_id||again.user_id!=actor.user_id||again.actor_type!=actor.actor_type{return Err(Error::Forbidden)}authorize_workspace(&ws,i,&reads,s.opa,s.roles).map_err(|_|Error::Forbidden)?;command(&mut c,"COMMIT",postgres::Transaction::Idle).map_err(|_|Error::OutcomeUnknown)?;
 let profiles=|tenant:&str,slug:&str|reads.worker_profile(tenant,slug);let owns=|tenant:&str,worker:&str,workspace:&str|reads.worker_owns(tenant,worker,workspace).map_err(|_|());let notified=Notifier{registry:s.workers,profiles:&profiles as &ProfileLookup<'_>,owns:&owns as &OwnershipLookup<'_>}.publish_task(&workspace,&d.task).map_or(0,|v|v.len() as u64);d.response.insert("notified_workers".into(),notified.into());let _=s.publisher.publish(&d.task);crate::postgres::board_events_http::publish::broadcast_recent(s.database,&actor.tenant_id,&d.board_id);Ok(d.response)})();
 match result{Ok(v)=>no_store(Response::json(201,&Value::Object(v))),Err(e)=>{let _=command(&mut c,"ROLLBACK",postgres::Transaction::Idle);match e{Error::Forbidden=>failure(403,"forbidden"),Error::Conflict=>failure(409,"ticket_conflict"),_=>failure(422,"invalid_ticket_request")}}}
}