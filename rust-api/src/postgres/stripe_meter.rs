//! Durable, immutable meter-event preparation. Network dispatch is separate.
use super::{
    Transaction,
    execution_claim::{command, one},
    usage,
};
use crate::{billing::meter, json::Value, timestamp::Timestamp};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
}
/// The caller supplies a trusted configured meter name, never worker metadata.
/// Serializes with usage charges and other preparations through the tenant row.
/// Does not set stripe_reported or send a network request.
pub fn prepare(
    database: &usage::Config,
    tenant: &str,
    event_name: &str,
    now: &Timestamp,
    limit: u16,
) -> Result<u64, Error> {
    if tenant.is_empty() || !(1..=1000).contains(&limit) {
        return Err(Error::Invalid);
    }
    meter::Event::new(event_name, "cus_validation", "validation", 1, 0, 0)
        .map_err(|_| Error::Invalid)?;
    let mut conn = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction).map_err(|_| Error::Unavailable)?;
    for sql in [
        "SET LOCAL statement_timeout='15s'",
        "SET LOCAL TIME ZONE 'UTC'",
    ] {
        let setting = conn.query(sql, &[]).map_err(|_| Error::Unavailable)?;
        if setting.command != "SET" || setting.transaction != Transaction::InTransaction {
            return Err(Error::Unavailable);
        }
    }
    let row=one(&mut conn,"SELECT jsonb_build_object('billing_model',billing_model,'customer',stripe_customer_id) FROM tenants WHERE id=$1 FOR UPDATE",&[Some(tenant)]).map_err(|_|Error::Unavailable)?.ok_or(Error::Invalid)?;
    if row.get("billing_model") != Some(&Value::String("metered".into())) {
        return Ok(0);
    }
    let Some(Value::String(customer)) = row.get("customer") else {
        return Err(Error::Invalid);
    };
    meter::Event::new(event_name, customer, "validation", 1, 0, 0).map_err(|_| Error::Invalid)?;
    let result = one(
        &mut conn,
        include_str!("../../sql/prepare_stripe_meter_events.sql"),
        &[
            Some(tenant),
            Some(customer),
            Some(event_name),
            Some(&now.isoformat()),
            Some(&limit.to_string()),
        ],
    )
    .map_err(|_| Error::Unavailable)?
    .ok_or(Error::Unavailable)?;
    let Some(Value::Number(count)) = result.get("count") else {
        return Err(Error::Unavailable);
    };
    let count = count.as_str().parse().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::Unavailable)?;
    Ok(count)
}
