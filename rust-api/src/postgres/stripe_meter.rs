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

#[derive(Debug, PartialEq, Eq)]
pub enum Dispatch {
    Idle,
    /// An earlier send has not been reconciled. Never automatically replay it.
    Blocked,
    Accepted,
    Reconcile,
}

/// Send at most one event. The committed sending marker survives process death.
/// Uncertain/rejected sends block subsequent sends for this tenant until an
/// operator reconciles them. No network call happens inside a DB transaction.
pub fn dispatch(
    database: &usage::Config,
    tenant: &str,
    now: &Timestamp,
    transport: &mut impl meter::Transport,
) -> Result<Dispatch, Error> {
    if tenant.is_empty() {
        return Err(Error::Invalid);
    }
    let mut conn = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction).map_err(|_| Error::Unavailable)?;
    let row = one(
        &mut conn,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE id=$1 FOR UPDATE",
        &[Some(tenant)],
    )
    .map_err(|_| Error::Unavailable)?
    .ok_or(Error::Invalid)?;
    drop(row);
    if one(&mut conn, "SELECT jsonb_build_object('blocked',true) FROM stripe_meter_outbox WHERE tenant_id=$1 AND (state='sending' OR (state='reconcile' AND attempt_count>0)) LIMIT 1", &[Some(tenant)])
        .map_err(|_| Error::Unavailable)?.is_some() {
        return Ok(Dispatch::Blocked);
    }
    let Some(row) = one(&mut conn, "SELECT jsonb_build_object('id',id,'name',event_name,'customer',customer_id,'amount',micro_cents,'timestamp',event_timestamp,'now',floor(extract(epoch FROM $2::timestamptz))::bigint) FROM stripe_meter_outbox WHERE tenant_id=$1 AND state='prepared' ORDER BY created_at,id LIMIT 1 FOR UPDATE", &[Some(tenant),Some(&now.isoformat())])
        .map_err(|_| Error::Unavailable)? else {
        return Ok(Dispatch::Idle);
    };
    let string = |key| match row.get(key) {
        Some(Value::String(s)) => Ok(s.as_str()),
        _ => Err(Error::Unavailable),
    };
    let number = |key| match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<i64>().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    };
    let id = string("id")?;
    let event = meter::Event::new(
        string("name")?,
        string("customer")?,
        id,
        number("amount")?,
        number("timestamp")?,
        number("now")?,
    );
    if event.is_err() {
        one(&mut conn, "WITH changed AS (UPDATE stripe_meter_outbox SET state='reconcile' WHERE id=$1::uuid AND tenant_id=$2 RETURNING id) SELECT jsonb_build_object('id',id) FROM changed", &[Some(id),Some(tenant)])
            .map_err(|_| Error::Unavailable)?.ok_or(Error::Unavailable)?;
        command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::Unavailable)?;
        return Ok(Dispatch::Reconcile);
    }
    one(&mut conn, "WITH changed AS (UPDATE stripe_meter_outbox SET state='sending',attempt_count=attempt_count+1,first_attempt_at=COALESCE(first_attempt_at,$3::timestamptz),last_attempt_at=$3::timestamptz WHERE id=$1::uuid AND tenant_id=$2 RETURNING id) SELECT jsonb_build_object('id',id) FROM changed", &[Some(id),Some(tenant),Some(&now.isoformat())])
        .map_err(|_| Error::Unavailable)?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::Unavailable)?;
    let accepted = event.map_err(|_| Error::Invalid)?.submit(transport).is_ok();
    // A failed acknowledgement transaction leaves the durable sending marker.
    // It must never cause an automatic second network submission.
    command(&mut conn, "BEGIN", Transaction::InTransaction).map_err(|_| Error::Unavailable)?;
    let result = one(
        &mut conn,
        include_str!("../../sql/finish_stripe_meter_event.sql"),
        &[
            Some(id),
            Some(tenant),
            Some(if accepted { "accepted" } else { "reconcile" }),
        ],
    )
    .map_err(|_| Error::Unavailable)?
    .ok_or(Error::Unavailable)?;
    if result.get("finished") != Some(&Value::Bool(true)) {
        return Err(Error::Unavailable);
    }
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::Unavailable)?;
    Ok(if accepted {
        Dispatch::Accepted
    } else {
        Dispatch::Reconcile
    })
}

/// Reconcile a prior send using its Stripe acknowledgement, obtained out of band
/// from the configured account by a trusted operator. Never sends or retries an
/// event. A bare event ID, guessed success, or acknowledgement for another frozen
/// payload is insufficient. This is an internal operation, not a public endpoint.
pub fn reconcile_accepted(
    database: &usage::Config,
    tenant: &str,
    id: &str,
    response: meter::Response,
) -> Result<(), Error> {
    if tenant.is_empty() || id.is_empty() {
        return Err(Error::Invalid);
    }
    let mut conn = database.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction).map_err(|_| Error::Unavailable)?;
    let row = one(&mut conn,
        "SELECT jsonb_build_object('id',id,'name',event_name,'customer',customer_id,'amount',micro_cents,'timestamp',event_timestamp) FROM stripe_meter_outbox WHERE id::text=$1 AND tenant_id=$2 AND state IN ('sending','reconcile','accepted') AND attempt_count>0 FOR UPDATE",
        &[Some(id),Some(tenant)])
        .map_err(|_| Error::Unavailable)?.ok_or(Error::Invalid)?;
    let string = |key| match row.get(key) {
        Some(Value::String(s)) => Ok(s.as_str()),
        _ => Err(Error::Unavailable),
    };
    let number = |key| match row.get(key) {
        Some(Value::Number(n)) => n.as_str().parse::<i64>().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    };
    // Reconciliation may happen long after the submission window has closed.
    // Validate the original payload, without pretending it is a new submission.
    let timestamp = number("timestamp")?;
    let event = meter::Event::new(
        string("name")?,
        string("customer")?,
        string("id")?,
        number("amount")?,
        timestamp,
        timestamp,
    )
    .map_err(|_| Error::Invalid)?;
    event.acknowledge(response).map_err(|_| Error::Invalid)?;
    let result = one(
        &mut conn,
        include_str!("../../sql/reconcile_stripe_meter_event.sql"),
        &[Some(id), Some(tenant)],
    )
    .map_err(|_| Error::Unavailable)?
    .ok_or(Error::Unavailable)?;
    if result.get("finished") != Some(&Value::Bool(true)) {
        return Err(Error::Unavailable);
    }
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::Unavailable)
}
