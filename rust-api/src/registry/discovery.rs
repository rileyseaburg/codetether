use super::{Error, Record, Registry, valid_name};
use crate::{json::Value, redis::Reply, timestamp::Timestamp};

/// Storage candidates only: callers still validate cards and authorize disclosure.
pub struct DiscoverySnapshot {
    pub live: Vec<(String, Record)>,
    pub stale: Vec<StaleRecord>,
}
/// Opaque evidence binds cleanup to the exact hash observed as stale.
pub struct StaleRecord {
    namespace: String,
    name: String,
    record: Option<Record>,
}
impl Registry {
    /// Match Python's strict age > limit boundary and future-clock tolerance.
    /// Missing/unparseable heartbeats remain candidates, as in the legacy broker.
    /// A nonpositive limit disables age filtering, but missing hashes are stale.
    pub fn scan(&self, max_age_seconds: i64, now: &Timestamp) -> Result<DiscoverySnapshot, Error> {
        self.scan_bounded(max_age_seconds, now, usize::MAX)
    }
    pub fn scan_bounded(
        &self,
        max_age_seconds: i64,
        now: &Timestamp,
        limit: usize,
    ) -> Result<DiscoverySnapshot, Error> {
        now.compare_naive(now).map_err(|_| Error::InvalidRecord)?;
        let mut snapshot = DiscoverySnapshot {
            live: Vec::new(),
            stale: Vec::new(),
        };
        let candidates = self.candidates(None)?;
        if candidates.len() > limit {
            return Err(Error::InvalidRecord);
        }
        let mut stored_bytes = 0usize;
        for name in candidates {
            let record = self.get(&name)?;
            if limit != usize::MAX
                && let Some(record) = &record
            {
                for (key, value) in &record.fields {
                    stored_bytes = stored_bytes
                        .checked_add(key.len())
                        .and_then(|n| n.checked_add(value.len()))
                        .ok_or(Error::InvalidRecord)?;
                }
                if stored_bytes > 8 * 1024 * 1024 {
                    return Err(Error::InvalidRecord);
                }
            }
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
                snapshot.stale.push(StaleRecord {
                    name,
                    record,
                    namespace: self.namespace.clone(),
                });
            } else if let Some(record) = record {
                snapshot.live.push((name, record));
            }
        }
        Ok(snapshot)
    }
    /// Remove a stale candidate only if no field changed after the scan.
    /// False means a concurrent update won; no retry against a newer snapshot.
    pub fn cleanup_stale(&self, stale: StaleRecord, now: &Timestamp) -> Result<bool, Error> {
        if stale.namespace != self.namespace {
            return Err(Error::InvalidRecord);
        }
        valid_name(&stale.name)?;
        let mut args = vec![
            "EVAL".into(),
            include_str!("cleanup.lua").into(),
            "3".into(),
            self.key(&stale.name),
            self.key("registry"),
            self.key("role:"),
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

impl Registry {
    /// Current cards with registry routing metadata. Older or invalid cards are
    /// retained in storage but not advertised as current protocol agents.
    /// Cleanup errors are surfaced rather than silently discarded.
    pub fn discover(
        &self,
        max_age_seconds: i64,
        cleanup: bool,
        now: &Timestamp,
    ) -> Result<Vec<Value>, Error> {
        self.discover_bounded(max_age_seconds, cleanup, now, usize::MAX)
    }
    pub fn discover_bounded(
        &self,
        max_age_seconds: i64,
        cleanup: bool,
        now: &Timestamp,
        limit: usize,
    ) -> Result<Vec<Value>, Error> {
        use crate::{
            json::{self, Object},
            protocol::v1::{AgentCard, WireModel},
        };
        let snapshot = self.scan_bounded(max_age_seconds, now, limit)?;
        let mut agents = vec![];
        for (name, record) in snapshot.live {
            let Some(card) = record
                .fields
                .get("card")
                .and_then(|raw| json::parse(raw).ok())
                .and_then(|raw| AgentCard::from_value(&raw).ok())
                .filter(|card| card.name() == name)
            else {
                continue;
            };
            let role = record
                .fields
                .get("role")
                .filter(|role| !role.is_empty())
                .map(String::as_str)
                .unwrap_or_else(|| {
                    name.split_once(':')
                        .map_or(name.as_str(), |(prefix, _)| prefix)
                })
                .to_owned();
            let last_seen = record
                .fields
                .get("last_seen")
                .filter(|raw| Timestamp::from_value(&Value::String((*raw).clone())).is_ok());
            agents.push(Value::Object(Object::from([
                ("name".into(), Value::String(name)),
                ("role".into(), Value::String(role)),
                (
                    "instance_id".into(),
                    record
                        .fields
                        .get("instance_id")
                        .cloned()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
                ("card".into(), card.to_value()),
                (
                    "models_supported".into(),
                    record
                        .fields
                        .get("models_supported")
                        .and_then(|raw| json::parse(raw).ok())
                        .unwrap_or(Value::Null),
                ),
                (
                    "last_seen".into(),
                    last_seen.cloned().map(Value::String).unwrap_or(Value::Null),
                ),
            ])));
        }
        if cleanup {
            for stale in snapshot.stale {
                self.cleanup_stale(stale, now)?;
            }
        }
        Ok(agents)
    }
    pub fn discover_by_role(&self, role: &str, now: &Timestamp) -> Result<Vec<Value>, Error> {
        if self.candidates(Some(role))?.is_empty() {
            return Ok(vec![]);
        }
        Ok(self.discover(120, true, now)?.into_iter().filter(|agent| {
            matches!(agent, Value::Object(object) if object.get("role") == Some(&Value::String(role.into())))
        }).collect())
    }
    pub fn get_card(&self, name: &str) -> Result<Option<crate::protocol::v1::AgentCard>, Error> {
        use crate::{
            json,
            protocol::v1::{AgentCard, WireModel},
        };
        Ok(self.get(name)?.and_then(|record| {
            record
                .fields
                .get("card")
                .and_then(|raw| json::parse(raw).ok())
                .and_then(|raw| AgentCard::from_value(&raw).ok())
                .filter(|card| card.name() == name)
        }))
    }
    pub fn register_card(
        &self,
        card: &crate::protocol::v1::AgentCard,
        role: Option<&str>,
        instance: Option<&str>,
        models: &[String],
        now: &Timestamp,
    ) -> Result<(), Error> {
        use crate::protocol::v1::WireModel;
        self.register(&card.to_value(), role, instance, models, now)
    }
}
