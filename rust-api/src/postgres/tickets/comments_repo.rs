//! Transactional comments and audit events.
//! Example: `use codetether_api::postgres::tickets::comments_repo::record_event;`
use super::*;
/// Record one tenant-scoped event; a non-null dedupe key is idempotent.
/// ```no_run
/// # use codetether_api::{json::Value, postgres::{Session, boards::auth::Actor, tickets::comments_repo::record_event}};
/// # fn example(c: &mut Session, actor: &Actor) {
/// let _ = record_event(c, actor, "board-uuid", "ticket-uuid", "ticket.updated", None, None, &Value::Null);
/// # }
/// ```
pub fn record_event(c: &mut Session, actor: &Actor, board_id: &str, ticket_id: &str, event_type: &str, claim_epoch: Option<i64>, dedupe_key: Option<&str>, payload: &Value) -> Result<(), Error> {
    let epoch = claim_epoch.map(|n| n.to_string());
    let payload = json::encode(payload);
    let row = one(c, "WITH inserted AS (INSERT INTO ticket_events (tenant_id,board_id,ticket_id,event_type,actor_type,actor_id,claim_epoch,dedupe_key,payload) SELECT $1,b.id,t.id,$4,$5,$6,$7::bigint,$8,$9::jsonb FROM tickets t JOIN boards b ON b.id=t.board_id AND b.tenant_id=t.tenant_id WHERE t.tenant_id=$1 AND b.id=$2::uuid AND t.id=$3::uuid ON CONFLICT DO NOTHING RETURNING seq) SELECT jsonb_build_object('scoped',EXISTS(SELECT 1 FROM tickets WHERE tenant_id=$1 AND board_id=$2::uuid AND id=$3::uuid),'inserted',(SELECT count(*) FROM inserted))", &[Some(&actor.tenant_id),Some(board_id),Some(ticket_id),Some(event_type),Some(actor.actor_type),Some(&actor.user_id),epoch.as_deref(),dedupe_key,Some(&payload)])?;
    if required(row)?.get("scoped") != Some(&Value::Bool(true)) { return Err(Error::Invalid); }
    Ok(())
}
/// Insert a validated comment and its event in the caller's transaction.
/// ```no_run
/// # use codetether_api::{json::{Object, Value}, postgres::{Session, boards::auth::Actor, tickets::comments_repo::add_comment}};
/// # fn example(c: &mut Session, actor: &Actor) {
/// let body = Object::from([("body".into(), Value::String("Reviewed".into()))]);
/// let _ = add_comment(c, actor, "ENG-1", &body);
/// # }
/// ```
pub fn add_comment(c: &mut Session, actor: &Actor, ticket_id_or_key: &str, body: &Object) -> Result<Option<Object>, Error> {
    if body.keys().any(|k| !["body","comment_kind","structured_payload"].contains(&k.as_str())) { return Err(Error::Invalid); }
    let content = text(body, "body")?;
    if !(1..=65536).contains(&content.chars().count()) { return Err(Error::Invalid); }
    let kind = if body.contains_key("comment_kind") { text(body,"comment_kind")? } else { "comment" };
    if !["comment","handoff","review_summary","blocker","system"].contains(&kind) { return Err(Error::Invalid); }
    let payload = match body.get("structured_payload") {
        None => "{}".into(), Some(v @ Value::Object(_)) => json::encode(v), _ => return Err(Error::Invalid),
    };
    let Some(ticket) = ticket(c,&actor.tenant_id,ticket_id_or_key,false)? else { return Ok(None) };
    let id = text(&ticket,"id")?;
    let comment = required(one(c,"WITH inserted AS (INSERT INTO ticket_comments (tenant_id,ticket_id,author_type,author_id,comment_kind,body,structured_payload) VALUES ($1,$2::uuid,$3,$4,$5,$6,$7::jsonb) RETURNING *) SELECT to_jsonb(inserted) FROM inserted", &[Some(&actor.tenant_id),Some(id),Some(actor.actor_type),Some(&actor.user_id),Some(kind),Some(content),Some(&payload)])?)?;
    let event_payload = Value::Object(Object::from([("comment_id".into(),Value::String(text(&comment,"id")?.into())),("comment_kind".into(),Value::String(kind.into()))]));
    let dedupe = format!("comment:{}",text(&comment,"id")?);
    record_event(c,actor,text(&ticket,"board_id")?,id,"ticket.commented",None,Some(&dedupe),&event_payload)?;
    Ok(Some(comment))
}