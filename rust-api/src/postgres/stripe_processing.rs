//! Internal processors consume only the authenticated, durable Stripe inbox.
//! Completing a stage must never mark unrelated billing stages complete.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
    user_subscription::{self, Applied, Event},
};
use crate::{json::Value, timestamp::Timestamp};
#[derive(Debug, PartialEq, Eq)]
pub enum UserStage {
    Applied,
    AlreadyApplied,
    UnknownCustomer,
    NotSubscription,
    Missing,
}
/// Process the consumer-billing stage for a single trusted inbox ID. The inbox
/// lock serializes competing consumers; effects, receipt, and stage marker are
/// committed together. Overall inbox status stays pending for other handlers.
pub fn process_user(config: &Config, event_id: &str, now: &Timestamp) -> Result<UserStage, Error> {
    if event_id.is_empty()
        || event_id.len() > 255
        || !event_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Error::Invalid);
    }
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let Some(row) = one(
        &mut conn,
        "SELECT jsonb_build_object('event_type',event_type,'payload',payload,'done',user_processed_at IS NOT NULL) FROM stripe_webhook_inbox WHERE event_id=$1 AND octet_length(payload::text)<=2097152 FOR UPDATE",
        &[Some(event_id)],
    )?
    else {
        return Ok(UserStage::Missing);
    };
    if row.get("done") == Some(&Value::Bool(true)) {
        return Ok(UserStage::AlreadyApplied);
    }
    let kind = text(&row, "event_type")?.ok_or(Error::Invalid)?;
    if !matches!(
        kind,
        "customer.subscription.created"
            | "customer.subscription.updated"
            | "customer.subscription.deleted"
    ) {
        return Ok(UserStage::NotSubscription);
    }
    let Some(Value::Object(payload)) = row.get("payload") else {
        return Err(Error::Invalid);
    };
    if text(payload, "id")? != Some(event_id) || text(payload, "type")? != Some(kind) {
        return Err(Error::Invalid);
    }
    let Some(Value::Object(data)) = payload.get("data") else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(subscription)) = data.get("object") else {
        return Err(Error::Invalid);
    };
    let event = Event::parse(event_id, kind, subscription)?;
    if user_subscription::apply_in_transaction(&mut conn, &event, now)? == Applied::UnknownCustomer
    {
        return Ok(UserStage::UnknownCustomer);
    }
    one(&mut conn,"WITH changed AS (UPDATE stripe_webhook_inbox SET user_processed_at=$2::timestamptz WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(UserStage::Applied)
}
