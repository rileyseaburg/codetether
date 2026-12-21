//! Pluggable replay protection for RFC 9449 DPoP `jti` values.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::Error;

/// Tracks seen `(jkt, jti)` pairs to prevent DPoP proof replay within the proof window.
pub trait ReplayGuard: Send + Sync {
    /// Record `(jkt, jti)` as used until `expires_at_secs`.
    /// Returns `Err(Error::DpopReplay)` if already seen and unexpired.
    fn check_and_record(&self, jkt: &str, jti: &str, now_secs: i64, ttl_secs: i64) -> Result<(), Error>;
}

/// Thread-safe in-memory replay guard with automatic expiry pruning.
#[derive(Default)]
pub struct InMemoryReplayGuard {
    entries: Mutex<HashMap<(String, String), i64>>,
}

impl InMemoryReplayGuard {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ReplayGuard for InMemoryReplayGuard {
    fn check_and_record(&self, jkt: &str, jti: &str, now_secs: i64, ttl_secs: i64) -> Result<(), Error> {
        let mut map = self
            .entries
            .lock()
            .map_err(|_| Error::Internal("replay guard lock poisoned".into()))?;
        map.retain(|_, &mut exp| exp > now_secs);
        let key = (jkt.to_string(), jti.to_string());
        if map.contains_key(&key) {
            return Err(Error::DpopReplay);
        }
        map.insert(key, now_secs + ttl_secs);
        Ok(())
    }
}
