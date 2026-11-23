//! Consumer subscription synchronization for already verified Stripe events.
//! This module does not authenticate webhooks or fetch current Stripe state.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
pub struct Event {
    id: String,
    kind: String,
    customer: String,
    subscription: Option<String>,
    price: Option<String>,
    status: String,
    start: Option<String>,
    end: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Applied {
    Duplicate,
    UnknownCustomer,
    Updated {
        user_id: String,
        conversion_id: Option<String>,
    },
}
fn identifier(value: &str) -> Result<String, Error> {
    if value.is_empty()
        || value.len() > 255
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Error::Invalid);
    }
    Ok(value.into())
}
fn period(value: Option<&Value>) -> Result<Option<String>, Error> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            let seconds = n.as_str().parse::<i64>().map_err(|_| Error::Invalid)?;
            if !(0..=253402300799).contains(&seconds) {
                return Err(Error::Invalid);
            }
            Ok(Some(
                Timestamp::from_epoch_seconds(seconds as f64)
                    .map_err(|_| Error::Invalid)?
                    .isoformat(),
            ))
        }
        _ => Err(Error::Invalid),
    }
}
impl Event {
    pub(super) fn checkout(id: &str, subscription: &Object) -> Result<Self, Error> {
        let mut event = Self::parse(id, "customer.subscription.updated", subscription)?;
        event.kind = "checkout.session.completed".into();
        Ok(event)
    }
    pub(super) fn customer(&self) -> &str {
        &self.customer
    }
    pub(super) fn subscription(&self) -> Option<&str> {
        self.subscription.as_deref()
    }
    pub(super) fn price(&self) -> Option<&str> {
        self.price.as_deref()
    }
    pub(super) fn status(&self) -> &str {
        &self.status
    }
    pub fn parse(id: &str, kind: &str, subscription: &Object) -> Result<Self, Error> {
        if !matches!(
            kind,
            "customer.subscription.created"
                | "customer.subscription.updated"
                | "customer.subscription.deleted"
        ) {
            return Err(Error::Invalid);
        }
        let id = identifier(id)?;
        let customer = match subscription.get("customer") {
            Some(Value::String(s)) => identifier(s)?,
            Some(Value::Object(o)) => identifier(text(o, "id")?.ok_or(Error::Invalid)?)?,
            _ => return Err(Error::Invalid),
        };
        let subscription_id = identifier(text(subscription, "id")?.ok_or(Error::Invalid)?)?;
        let deleted = kind == "customer.subscription.deleted";
        let status = if deleted {
            "canceled"
        } else {
            text(subscription, "status")?.ok_or(Error::Invalid)?
        };
        if !matches!(
            status,
            "incomplete"
                | "incomplete_expired"
                | "trialing"
                | "active"
                | "past_due"
                | "canceled"
                | "unpaid"
                | "paused"
        ) {
            return Err(Error::Invalid);
        }
        let first = match subscription.get("items") {
            None | Some(Value::Null) if deleted => None,
            Some(Value::Object(items)) => match items.get("data") {
                Some(Value::Array(items)) if items.len() <= 100 => match items.first() {
                    None => None,
                    Some(Value::Object(item)) => Some(item),
                    _ => return Err(Error::Invalid),
                },
                _ => return Err(Error::Invalid),
            },
            _ => return Err(Error::Invalid),
        };
        let price = if deleted {
            None
        } else {
            match first.and_then(|v| v.get("price")) {
                Some(Value::Object(price)) => {
                    Some(identifier(text(price, "id")?.ok_or(Error::Invalid)?)?)
                }
                Some(Value::String(id)) => Some(identifier(id)?),
                None | Some(Value::Null) => None,
                _ => return Err(Error::Invalid),
            }
        };
        // Preserve the existing first-item tier selection; use its billing period
        // on current Stripe payloads, with legacy subscription-level fallback.
        let start = period(
            first
                .and_then(|v| v.get("current_period_start"))
                .or_else(|| subscription.get("current_period_start")),
        )?;
        let end = period(
            first
                .and_then(|v| v.get("current_period_end"))
                .or_else(|| subscription.get("current_period_end")),
        )?;
        if let (Some(start), Some(end)) = (&start, &end)
            && start > end
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            id,
            kind: kind.into(),
            customer,
            subscription: if deleted { None } else { Some(subscription_id) },
            price,
            status: status.into(),
            start,
            end,
        })
    }
}
/// Receipt, tier/usage changes and marketing conversion commit together. Unknown
/// customers are not marked processed, so a later account link can retry safely.
pub fn apply_verified(config: &Config, event: &Event, now: &Timestamp) -> Result<Applied, Error> {
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    let result = apply_in_transaction(&mut conn, event, now)?;
    if matches!(result, Applied::UnknownCustomer) {
        return Ok(result); // Drop rolls back the speculative receipt.
    }
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
/// Caller owns BEGIN/COMMIT and must roll back on UnknownCustomer or error.
/// This allows inbox stage completion and billing effects to commit together.
pub(super) fn apply_in_transaction(
    conn: &mut Session,
    event: &Event,
    now: &Timestamp,
) -> Result<Applied, Error> {
    let receipt = one(
        conn,
        "WITH added AS (INSERT INTO stripe_events(event_id,event_type,customer_id,subscription_id,processed_at) VALUES ($1,$2,$3,$4,$5::timestamptz) ON CONFLICT DO NOTHING RETURNING event_id) SELECT to_jsonb(added) FROM added",
        &[
            Some(&event.id),
            Some(&event.kind),
            Some(&event.customer),
            event.subscription.as_deref(),
            Some(&now.isoformat()),
        ],
    )?;
    if receipt.is_none() {
        return Ok(Applied::Duplicate);
    }
    let users = rows(
        conn,
        "SELECT jsonb_build_object('id',id,'email',email) FROM users WHERE stripe_customer_id=$1 ORDER BY id LIMIT 2 FOR UPDATE",
        &[Some(&event.customer)],
    )?;
    let user = match users.as_slice() {
        [] => return Ok(Applied::UnknownCustomer),
        [user] => user,
        _ => return Err(Error::Conflict),
    };
    let user_id = text(user, "id")?.ok_or(Error::Unavailable)?;
    one(conn,"SELECT jsonb_build_object('sync',sync_user_tier_from_stripe($1,$2,$3,$4,$5,$6::timestamptz,$7::timestamptz))",&[Some(user_id),Some(&event.customer),event.subscription.as_deref(),event.price.as_deref(),Some(&event.status),event.start.as_deref(),event.end.as_deref()])?.ok_or(Error::Unavailable)?;
    one(conn,"WITH changed AS (UPDATE stripe_events SET user_id=$2 WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(&event.id),Some(user_id)])?.ok_or(Error::Unavailable)?;
    let conversion_id = if event.kind != "customer.subscription.deleted" && super::conversion_record::enabled() {
        let digest: String = crate::hash::sha256(event.id.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let id = format!("stripe-{digest}");
        one(conn,"WITH added AS (INSERT INTO conversion_events(id,event_type,email,user_id,value_dollars,order_id,metadata,created_at) VALUES ($1,'subscription',$2,$3,29.00,$4,jsonb_build_object('stripe_event_id',$5::text),$6::timestamptz) RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(&id),text(user,"email")?,Some(user_id),event.subscription.as_deref(),Some(&event.id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
        Some(id)
    } else {
        None
    };
    Ok(Applied::Updated {
        user_id: user_id.into(),
        conversion_id,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_item_periods_override_legacy_subscription_periods() {
        let Value::Object(row)=crate::json::parse(r#"{"id":"sub_test","customer":"cus_test","status":"active","current_period_start":1,"current_period_end":2,"items":{"data":[{"price":{"id":"price_test"},"current_period_start":100,"current_period_end":200}]}}"#).unwrap()else{panic!()};
        let event = Event::parse("evt_test", "customer.subscription.updated", &row).unwrap();
        assert_eq!(event.start, period(Some(&Value::from(100_u64))).unwrap());
        assert_eq!(event.end, period(Some(&Value::from(200_u64))).unwrap());
        assert!(Event::parse("evt_test", "unknown", &row).is_err());
        let Value::Object(legacy)=crate::json::parse(r#"{"id":"sub_test","customer":"cus_test","status":"active","current_period_start":1,"current_period_end":2,"items":{"data":[{"price":{"id":"price_test"}}]}}"#).unwrap()else{panic!()};
        let event = Event::parse("evt_legacy", "customer.subscription.updated", &legacy).unwrap();
        assert_eq!(event.start, period(Some(&Value::from(1_u64))).unwrap());
        assert_eq!(event.end, period(Some(&Value::from(2_u64))).unwrap());
    }
}
