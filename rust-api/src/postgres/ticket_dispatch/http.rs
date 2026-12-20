//! Authenticated ticket dispatch endpoint.
use super::repo;
use crate::{conversations::{access::authorize_workspace,resume_notify::{Notifier,ProfileLookup,OwnershipLookup}},execution::store::Publisher,http::{Request,Response},json::{Object,Value},policy::{Opa,access::IdentityVerifier,input::RoleConfig},postgres::{self,execution_claim::{Error,command},execution_rest::{failure,no_store},loop_http::Services,usage::Config,boards::{self,auth}},routing, timestamp::Timestamp,workers::ConnectedRegistry};
/// Dispatch dependencies; example: `let _ = std::mem::size_of::<DispatchServices<'static, fn(&crate::execution::AgentTask)->Result<(),()>>>();`.
pub struct DispatchServices<'a,P>{pub database:&'a Config,pub opa:&'a Opa,pub roles:&'a RoleConfig,pub routing:&'a routing::Config,pub workers:&'a ConnectedRegistry,pub publisher:P}
/// Extract an exact ticket dispatch path.
/// ```rust
/// use codetether_api::postgres::ticket_dispatch::http::parse_route;
/// assert_eq!(parse_route("/v1/tickets/ENG-1/dispatch").as_deref(),Some("ENG-1"));
/// ```
pub fn parse_route(path:&str)->Option<String>{if path.contains('?')||path.bytes().any(|b|b<32||b==127){return None}let p:Vec<_>=path.split('/').collect();match p.as_slice(){["","v1","tickets",k,"dispatch"]if !k.is_empty()&&!matches!(*k,"."|"..")&&!k.bytes().any(|b|b<=32||b==127||b==b'%')=>Some((*k).into()),_=>None}}
/// Whether this path belongs to the dispatch endpoint; example: `assert!(recognizes("/v1/tickets/ENG-1/dispatch"));`.
pub fn recognizes(path:&str)->bool{parse_route(path).is_some()}
/// Authorize, commit, then best-effort notify the workspace and event stream.
/// ```no_run
/// # use codetether_api::{http::{Request,Response},policy::access::IdentityVerifier,postgres::ticket_dispatch::http::{DispatchServices,handle},timestamp::Timestamp};
/// # fn example<P>(r:&Request,i:&impl IdentityVerifier,s:DispatchServices<'_,P>,n:&Timestamp)->Response { handle(r,i,s,n) }
/// ```
pub fn handle<P:Publisher>(r:&Request,i:&impl IdentityVerifier,s:DispatchServices<'_,P>,now:&Timestamp)->Response{
 if !boards::enabled(){return failure(404,"boards_disabled")}let Some(key)=parse_route(r.path())else{return failure(404,"ticket_not_found")};if r.method!="POST"{let mut x=failure(405,"method_not_allowed");x.headers.push(("Allow".into(),"POST".into()));return x}if r.target.contains('?'){return failure(422,"invalid_ticket_request")}
 let base=Services{database:s.database,opa:s.opa,roles:s.roles};let actor=match auth::authorize(i,&base,"tickets:write","ticket",&key){Ok(a)=>a,Err(e)=>return err(e)};let body=if r.body.is_empty(){Object::new()}else{match auth::parse_json_object(r,1024*1024){Ok(b)=>b,Err(e)=>return err(e)}};
 let reads=match postgres::conversations::Database::from_config(s.database){Ok(d)=>d,Err(_)=>return failure(503,"workspace_unavailable")};let mut quick=match auth::open_tenant_tx(&base,&actor.tenant_id){Ok(c)=>c,Err(e)=>return err(e)};let resolved:Result<Option<String>,Error>=repo::resolve_workspace_id(&mut quick,&actor.tenant_id,&key,body.get("workspace_id").and_then(|v|match v{Value::String(x)=>Some(x.as_str()),_=>None}));let _=command(&mut quick,"ROLLBACK",postgres::Transaction::Idle);let ws:String=match resolved{Ok(Some(x))=>x,Ok(None)=>return failure(404,"ticket_not_found"),Err(e)=>return err(e)};
 let workspace=match authorize_workspace(&ws,i,&reads,s.opa,s.roles){Ok(w)=>w,Err(_)=>return failure(403,"forbidden")};let mut c=match auth::open_tenant_tx(&base,&actor.tenant_id){Ok(c)=>c,Err(e)=>return err(e)};
 let result=(||{let d=repo::dispatch_ticket(&mut c,&actor,&key,&body,&workspace,now)?;let Some(mut d)=d else{return Ok(None)};let again=auth::authorize(i,&base,"tickets:write","ticket",&key)?;if again.tenant_id!=actor.tenant_id||again.user_id!=actor.user_id||again.actor_type!=actor.actor_type{return Err(Error::Forbidden)};authorize_workspace(&ws,i,&reads,s.opa,s.roles).map_err(|_|Error::Forbidden)?;command(&mut c,"COMMIT",postgres::Transaction::Idle).map_err(|_|Error::OutcomeUnknown)?;
 let profiles=|tenant:&str,slug:&str|reads.worker_profile(tenant,slug);let owns=|tenant:&str,worker:&str,workspace:&str|reads.worker_owns(tenant,worker,workspace).map_err(|_|());let notified=Notifier{registry:s.workers,profiles:&profiles as &ProfileLookup<'_>,owns:&owns as &OwnershipLookup<'_>}.publish_task(&workspace,&d.task).map_or(0,|v|v.len() as u64);d.response.insert("notified_workers".into(),notified.into());let _=s.publisher.publish(&d.task);crate::postgres::board_events_http::publish::broadcast_recent(s.database,&actor.tenant_id,&d.board_id);Ok(Some(d.response))})();
 match result{Ok(Some(v))=>no_store(Response::json(201,&Value::Object(v))),Ok(None)=>{let _=command(&mut c,"ROLLBACK",postgres::Transaction::Idle);failure(404,"ticket_not_found")},Err(e)=>{let _=command(&mut c,"ROLLBACK",postgres::Transaction::Idle);err(e)}}
}
fn err(e:Error)->Response{match e{Error::Invalid=>failure(422,"invalid_ticket_request"),Error::Forbidden=>failure(403,"forbidden"),Error::Conflict=>failure(409,"ticket_conflict"),Error::OutcomeUnknown=>failure(503,"ticket_outcome_unknown"),Error::Unavailable=>failure(503,"ticket_unavailable")}}