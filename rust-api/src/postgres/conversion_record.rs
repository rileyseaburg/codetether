//! Internal durable conversion recording. Callers supply a stable event identifier
//! and trusted server time; forwarding must happen only after `record` succeeds.
//! This is not a public ingestion endpoint or a tenant authorization boundary.
use super::{
    Transaction,
    execution_claim::{Error, command},
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};

/// Retain the legacy opt-out for automatic billing conversions.
pub fn enabled() -> bool {
    enabled_value(std::env::var("CONVERSION_TRACKING_ENABLED").ok().as_deref())
}
fn enabled_value(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.eq_ignore_ascii_case("true"))
}
#[cfg(test)]
mod enable_tests {
    #[test]
    fn legacy_conversion_opt_out() {
        for value in [None, Some("true"), Some("TRUE")] {
            assert!(super::enabled_value(value));
        }
        for value in [Some("false"), Some("0"), Some("")] {
            assert!(!super::enabled_value(value));
        }
    }
}

pub struct Event {
    pub event_type: String,
    pub email: Option<String>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub gclid: Option<String>,
    pub variant_ids: Object,
    pub value_cents: Option<u64>,
    pub order_id: Option<String>,
    pub metadata: Object,
}
impl Event {
    pub fn value_cents(&self) -> u64 {
        self.value_cents.unwrap_or(match self.event_type.as_str() {
            "signup" => 500,
            "trial_start" => 1500,
            "subscription" => 2900,
            "subscription_upgrade" => 4900,
            _ => 0,
        })
    }
    fn validate(&self, id: &str) -> Result<(), Error> {
        let text =
            |s: &str, limit| !s.is_empty() && s.len() <= limit && !s.chars().any(char::is_control);
        if !text(id, 128)
            || !text(&self.event_type, 128)
            || self.value_cents() > 9_999_999_999
            || [
                &self.email,
                &self.user_id,
                &self.session_id,
                &self.gclid,
                &self.order_id,
            ]
            .iter()
            .any(|s| s.as_ref().is_some_and(|s| !text(s, 2048)))
            || self.variant_ids.iter().count() > 128
            || self
                .variant_ids
                .iter()
                .any(|(k, v)| !text(k, 256) || !matches!(v, Value::String(s) if text(s,256)))
            || json::encode(&Value::Object(self.metadata.clone())).len() > 65536
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// An existing id is a conflict, never an instruction to send twice. After an
/// uncertain commit, inspect the supplied id before deciding whether to retry.
/// `order_id` remains metadata: separate conversions can share an order.
pub fn record(config: &Config, id: &str, event: &Event, now: &Timestamp) -> Result<(), Error> {
    event.validate(id)?;
    let cents = event.value_cents();
    let value = format!("{}.{:02}", cents / 100, cents % 100);
    let variants = json::encode(&Value::Object(event.variant_ids.clone()));
    let metadata = json::encode(&Value::Object(event.metadata.clone()));
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let result = conn
        .query(
            include_str!("../../sql/conversion_record.sql"),
            &[
                Some(id),
                Some(&event.event_type),
                event.email.as_deref(),
                event.user_id.as_deref(),
                event.session_id.as_deref(),
                event.gclid.as_deref(),
                Some(&variants),
                Some(&value),
                event.order_id.as_deref(),
                Some(&metadata),
                Some(&now.isoformat()),
            ],
        )
        .map_err(|error| match error {
            super::Error::Server(code) if &code == b"23505" => Error::Conflict,
            _ => Error::Unavailable,
        })?;
    if result.command != "INSERT 0 1" || result.transaction != Transaction::InTransaction {
        return Err(Error::Unavailable);
    }
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event() -> Event {
        Event {
            event_type: "signup".into(),
            email: None,
            user_id: None,
            session_id: None,
            gclid: None,
            variant_ids: Object::new(),
            value_cents: None,
            order_id: None,
            metadata: Object::new(),
        }
    }
    #[test]
    fn exact_values_and_bounded_inputs() {
        let mut e = event();
        assert_eq!(e.value_cents(), 500);
        e.value_cents = Some(0);
        assert_eq!(e.value_cents(), 0);
        assert_eq!(e.validate("id"), Ok(()));
        e.value_cents = Some(10_000_000_000);
        assert_eq!(e.validate("id"), Err(Error::Invalid));
        e.value_cents = None;
        e.gclid = Some("bad\0id".into());
        assert_eq!(e.validate("id"), Err(Error::Invalid));
        e.gclid = None;
        e.variant_ids.insert("test".into(), Value::Null);
        assert_eq!(e.validate("id"), Err(Error::Invalid));
    }
}
