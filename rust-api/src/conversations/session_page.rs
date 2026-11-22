//! Search and pagination for already-authorized session lists.
use super::worker_message::truthy;
use crate::json::{Object, Value};
use std::cmp::Ordering;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidSortKey;
enum Key {
    Text(String),
    Integer(String),
    Float(f64),
}
fn integer_cmp(a: &str, b: &str) -> Ordering {
    let (an, a) = (a.starts_with('-'), a.trim_start_matches('-'));
    let (bn, b) = (b.starts_with('-'), b.trim_start_matches('-'));
    match (an, bn) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => {
            let order = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
            if an { order.reverse() } else { order }
        }
    }
}
fn int_float(a: &str, b: f64) -> Ordering {
    if b == f64::INFINITY {
        return Ordering::Less;
    }
    if b == f64::NEG_INFINITY {
        return Ordering::Greater;
    }
    integer_cmp(a, &format!("{:.0}", b.trunc())).then_with(|| {
        if b.fract() > 0.0 {
            Ordering::Less
        } else if b.fract() < 0.0 {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    })
}
impl Key {
    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Integer(a), Self::Integer(b)) => integer_cmp(a, b),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (Self::Integer(a), Self::Float(b)) => int_float(a, *b),
            (Self::Float(a), Self::Integer(b)) => int_float(b, *a).reverse(),
            _ => unreachable!("key kinds checked before sorting"),
        }
    }
}
fn key(session: &Object) -> Result<Key, InvalidSortKey> {
    let value = session
        .get("updated")
        .filter(|v| truthy(v))
        .or_else(|| session.get("created").filter(|v| truthy(v)));
    match value {
        None => Ok(Key::Text(String::new())),
        Some(Value::String(s)) => Ok(Key::Text(s.clone())),
        Some(Value::Bool(true)) => Ok(Key::Integer("1".into())),
        Some(Value::Number(n)) if !n.as_str().contains(['.', 'e', 'E']) => {
            Ok(Key::Integer(n.as_str().into()))
        }
        Some(Value::Number(n)) => Ok(Key::Float(n.as_str().parse().map_err(|_| InvalidSortKey)?)),
        _ => Err(InvalidSortKey),
    }
}
pub fn matches(session: &Object, query: &str) -> bool {
    let needle = query
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
        .to_lowercase();
    if needle.is_empty() {
        return true;
    }
    let contains = |v: &Value| matches!(v,Value::String(s) if s.to_lowercase().contains(&needle));
    if ["id", "title", "project_id", "directory", "agent", "model"]
        .iter()
        .any(|k| session.get(*k).is_some_and(contains))
    {
        return true;
    }
    match session.get("summary") {
        Some(Value::Object(summary)) => summary
            .values()
            .any(|v| contains(v) || matches!(v,Value::Array(a) if a.iter().any(contains))),
        Some(v) => contains(v),
        None => false,
    }
}
pub fn page(
    sessions: &[Object],
    limit: i64,
    offset: i64,
    query: Option<&str>,
    source: &str,
    synced_at: Value,
) -> Result<Value, InvalidSortKey> {
    let limit = limit.clamp(1, 200) as usize;
    let offset = offset.max(0) as usize;
    let mut filtered = sessions
        .iter()
        .filter(|s| query.is_none_or(|q| matches(s, q)))
        .map(|s| Ok((key(s)?, s)))
        .collect::<Result<Vec<_>, InvalidSortKey>>()?;
    if let Some((first, _)) = filtered.first() {
        let text = matches!(first, Key::Text(_));
        if filtered
            .iter()
            .any(|(key, _)| matches!(key, Key::Text(_)) != text)
        {
            return Err(InvalidSortKey);
        }
    }
    filtered.sort_by(|(a, _), (b, _)| b.compare(a));
    let total = filtered.len();
    let selected: Vec<_> = filtered
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(_, s)| Value::Object(s.clone()))
        .collect();
    let more = offset.saturating_add(selected.len()) < total;
    Ok(Value::Object(Object::from([
        ("sessions".into(), Value::Array(selected)),
        ("total".into(), Value::from(total as u64)),
        ("limit".into(), Value::from(limit as u64)),
        ("offset".into(), Value::from(offset as u64)),
        ("hasMore".into(), Value::Bool(more)),
        ("source".into(), Value::String(source.into())),
        ("synced_at".into(), synced_at),
    ])))
}
