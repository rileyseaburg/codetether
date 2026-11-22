use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
/// Evaluate an already-fetched worker row. Storage failure/missing rows must
/// supply None, not an assumed active worker. This check does not authenticate it.
pub fn worker_recent(record: Option<&Object>, max_age_seconds: i64, now: &Timestamp) -> bool {
    let Some(record) = record else {
        return false;
    };
    if record.get("status") != Some(&Value::String("active".into())) {
        return false;
    }
    let last_seen = record
        .get("last_seen")
        .filter(|v| truthy(v))
        .or_else(|| record.get("last_heartbeat"));
    let Some(Value::String(last_seen)) = last_seen else {
        return false;
    };
    // datetime.fromisoformat in the Python helper accepts ISO strings, not
    // epoch numbers. Invalid row values never count as a live worker here.
    let Ok(last_seen) = Timestamp::from_value(&Value::String(last_seen.replace('Z', "+00:00")))
    else {
        return false;
    };
    now.elapsed_utc_micros(&last_seen) <= i128::from(max_age_seconds) * 1_000_000
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        Value::Number(v) => v.as_str().parse::<f64>().is_ok_and(|v| v != 0.0),
    }
}
