//! Tenant-scoped SQL replay; example: `use codetether_api::postgres::board_events_http::replay::fetch_events_after;`.
use crate::{json::{Object, Value}, postgres::{Session, execution_claim::{Error, rows}}};

/// Fetch ascending events in a caller-owned tenant transaction; limit is clamped to 1..=200.
/// Payloads expose only validated UUIDs, unsigned integers, and fixed metadata enums.
/// ```no_run
/// # use codetether_api::postgres::{Session, board_events_http::replay::fetch_events_after};
/// fn replay(c: &mut Session) {
///     let _ = fetch_events_after(c, "tenant-1", "01234567-89ab-cdef-0123-456789abcdef", 0, 200);
/// }
/// ```
pub fn fetch_events_after(c: &mut Session, tenant_id: &str, board_id: &str, after_seq: u64, limit: u32) -> Result<Vec<(u64, String, Value)>, Error> {
    // PostgreSQL BIGSERIAL cannot produce a value above i64::MAX.
    if after_seq > i64::MAX as u64 { return Ok(Vec::new()); }
    let after = after_seq.to_string();
    let limit = limit.clamp(1, 200).to_string();
    rows(c, "SELECT jsonb_build_object(
        'seq',seq,'board_id',board_id,'ticket_id',ticket_id,'event_type',event_type,
        'actor_type',actor_type,'actor_id',actor_id,'claim_epoch',claim_epoch,
        'payload',payload,'created_at',created_at)
        FROM ticket_events WHERE tenant_id = $1 AND board_id = $2::uuid
        AND seq > $3::bigint ORDER BY seq ASC LIMIT $4::integer",
        &[Some(tenant_id), Some(board_id), Some(&after), Some(&limit)])?
        .into_iter().map(|mut row| {
            let seq = match row.get("seq") {
                Some(Value::Number(n)) => n.as_str().parse::<u64>().map_err(|_| Error::Unavailable)?,
                _ => return Err(Error::Unavailable),
            };
            let name = match row.get("event_type") {
                Some(Value::String(s)) => s.clone(), _ => return Err(Error::Unavailable),
            };
            let payload = row.remove("payload").ok_or(Error::Unavailable)?;
            row.insert("payload".into(), scrub(&payload));
            Ok((seq, name, Value::Object(row)))
        }).collect()
}

/// Keep typed metadata only; example: `scrub(&Value::Null) == Value::Object(Object::new())`.
pub(super) fn scrub(value: &Value) -> Value {
    let Value::Object(object) = value else { return Value::Object(Object::new()); };
    let safe: Object = object.iter().filter(|(key, value)| match value {
        Value::Number(n) => ["version", "claim_epoch", "ticket_number", "priority", "spawn_depth", "claim_attempts"]
            .contains(&key.as_str()) && n.as_str().parse::<u64>().is_ok_and(|n| n <= i64::MAX as u64),
        Value::String(s) if ["id", "board_id", "ticket_id", "column_id", "parent_ticket_id",
            "root_ticket_id", "comment_id", "source_ticket_id", "target_ticket_id"].contains(&key.as_str()) =>
            s.len() == 36 && s.bytes().enumerate().all(|(i, b)|
                if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() }),
        Value::String(s) => matches!((key.as_str(), s.as_str()),
            ("comment_kind", "comment" | "handoff" | "review_summary" | "blocker" | "system")
            | ("ticket_type", "task" | "bug" | "epic" | "story" | "subtask")
            | ("relation_type", "blocks" | "relates_to" | "duplicates")
            | ("category", "backlog" | "ready" | "in_progress" | "done" | "cancelled")),
        _ => false,
    }).map(|(key, value)| (key.clone(), value.clone())).collect();
    Value::Object(safe)
}