//! Merge already-authorized source and durable session records. No storage or
//! authorization happens here; callers must validate both sources first.
use super::worker_message::{timestamp, truthy};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
use std::collections::BTreeMap;
pub fn merge(source: &[Object], persisted: &[Object]) -> Vec<Object> {
    if source.is_empty() || persisted.is_empty() {
        return source.to_vec();
    }
    let mut by_id = BTreeMap::new();
    for row in source {
        if let Some(Value::String(id)) = row.get("id")
            && !id.is_empty()
        {
            by_id.insert(id.clone(), row.clone());
        }
    }
    for row in persisted {
        let Some(Value::String(id)) = row
            .get("id")
            .filter(|v| matches!(v,Value::String(s) if !s.is_empty()))
        else {
            continue;
        };
        let combined = if let Some(source) = by_id.get(id) {
            let mut combined = row.clone();
            for (key, value) in source.iter() {
                combined.insert(key.clone(), value.clone());
            }
            if let (Some(Value::Object(old)), Some(Value::Object(new))) =
                (row.get("summary"), source.get("summary"))
            {
                let mut summary = old.clone();
                for (key, value) in new.iter() {
                    summary.insert(key.clone(), value.clone());
                }
                combined.insert("summary".into(), Value::Object(summary));
            }
            combined
        } else {
            row.clone()
        };
        by_id.insert(id.clone(), combined);
    }
    let minimum = Timestamp::from_value(&Value::String("0001-01-01T00:00:00".into()))
        .expect("constant timestamp");
    let key = |row: &Object| {
        let date = |primary, alias| {
            let raw = row
                .get(primary)
                .filter(|v| truthy(v))
                .or_else(|| row.get(alias));
            let normalized = timestamp(raw)?;
            // Numeric strings are not epoch values in datetime.fromisoformat.
            if normalized.as_bytes().get(4) != Some(&b'-') {
                return None;
            }
            Timestamp::from_value(&Value::String(normalized))
                .ok()
                .map(|t| t.elapsed_utc_micros(&minimum))
        };
        let created = date("created_at", "created");
        let updated = date("updated_at", "updated");
        let id = match row.get("id") {
            Some(Value::String(id)) => id.clone(),
            _ => String::new(),
        };
        (updated.or(created).unwrap_or(0), created.unwrap_or(0), id)
    };
    let mut result: Vec<_> = by_id.into_values().collect();
    result.sort_by_cached_key(|row| std::cmp::Reverse(key(row)));
    result
}
