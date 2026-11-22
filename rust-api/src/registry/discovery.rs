use super::{Error, Record, Registry, valid_name};
use crate::{json::Value, redis::Reply, timestamp::Timestamp};

/// Storage candidates only: callers still validate cards and authorize disclosure.
pub struct DiscoverySnapshot {
    pub live: Vec<(String, Record)>,
    pub stale: Vec<StaleRecord>,
}
/// Opaque evidence binds cleanup to the exact hash observed as stale.
pub struct StaleRecord {
    name: String,
    record: Option<Record>,
}
impl Registry {
    /// Match Python's strict age > limit boundary and future-clock tolerance.
    /// Missing/unparseable heartbeats remain candidates, as in the legacy broker.
    /// A nonpositive limit disables age filtering, but missing hashes are stale.
    pub fn scan(&self, max_age_seconds: i64, now: &Timestamp) -> Result<DiscoverySnapshot, Error> {
        now.compare_naive(now).map_err(|_| Error::InvalidRecord)?;
        let mut snapshot = DiscoverySnapshot {
            live: Vec::new(),
            stale: Vec::new(),
        };
        for name in self.candidates(None)? {
            let record = self.get(&name)?;
            let stale = match &record {
                None => true,
                Some(record) => record
                    .fields
                    .get("last_seen")
                    .and_then(|text| Timestamp::from_value(&Value::String(text.clone())).ok())
                    .and_then(|last| now.elapsed_naive_micros(&last).ok())
                    .is_some_and(|age| {
                        max_age_seconds > 0 && age > i128::from(max_age_seconds) * 1_000_000
                    }),
            };
            if stale {
                snapshot.stale.push(StaleRecord { name, record });
            } else if let Some(record) = record {
                snapshot.live.push((name, record));
            }
        }
        Ok(snapshot)
    }
    /// Remove a stale candidate only if no field changed after the scan.
    /// False means a concurrent update won; no retry against a newer snapshot.
    pub fn cleanup_stale(&self, stale: StaleRecord, now: &Timestamp) -> Result<bool, Error> {
        valid_name(&stale.name)?;
        let mut args = vec![
            "EVAL".into(),
            include_str!("cleanup.lua").into(),
            "2".into(),
            format!("agents:{}", stale.name),
            "agents:registry".into(),
            stale.name,
            now.isoformat(),
            stale
                .record
                .as_ref()
                .map_or(0, |r| r.fields.len())
                .to_string(),
        ];
        if let Some(record) = stale.record {
            for (key, value) in record.fields {
                args.extend([key, value]);
            }
        }
        match self
            .client
            .command(&args.iter().map(|arg| arg.as_bytes()).collect::<Vec<_>>())?
        {
            Reply::Integer(result @ (0 | 1)) => Ok(result == 1),
            _ => Err(Error::InvalidRecord),
        }
    }
}
