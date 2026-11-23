//! Durable equivalent of the legacy invoice notification logs. No charging or
//! entitlement change is performed by either paid or payment-failed events.
use super::{
    Transaction,
    execution_claim::{Error, command, one, rows, text},
    usage::Config,
};
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Applied {
    Recorded,
    Duplicate,
    Missing,
    NotInvoice,
}
fn identifier(o: &Object, key: &str) -> Result<String, Error> {
    let s = match o.get(key) {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Object(o)) => text(o, "id")?.ok_or(Error::Invalid)?,
        _ => return Err(Error::Invalid),
    };
    if s.is_empty() || s.len() > 255 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(Error::Invalid);
    }
    Ok(s.into())
}
fn integer(o: &Object, key: &str) -> Result<i64, Error> {
    match o.get(key) {
        None => Ok(0),
        Some(Value::Number(n)) => n
            .as_str()
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .ok_or(Error::Invalid),
        _ => Err(Error::Invalid),
    }
}
pub fn process(config: &Config, event_id: &str, now: &Timestamp) -> Result<Applied, Error> {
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
        "SELECT jsonb_build_object('event_type',event_type,'payload',payload,'status',status) FROM stripe_webhook_inbox WHERE event_id=$1 AND octet_length(payload::text)<=2097152 FOR UPDATE",
        &[Some(event_id)],
    )?
    else {
        return Ok(Applied::Missing);
    };
    let kind = text(&row, "event_type")?.ok_or(Error::Invalid)?;
    if !matches!(kind, "invoice.paid" | "invoice.payment_failed") {
        return Ok(Applied::NotInvoice);
    }
    if text(&row, "status")? == Some("completed") {
        return Ok(Applied::Duplicate);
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
    let Some(Value::Object(invoice)) = data.get("object") else {
        return Err(Error::Invalid);
    };
    let id = identifier(invoice, "id")?;
    let customer = identifier(invoice, "customer")?;
    let currency = text(invoice, "currency")?.ok_or(Error::Invalid)?;
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(Error::Invalid);
    }
    let amount = integer(
        invoice,
        if kind == "invoice.paid" {
            "amount_paid"
        } else {
            "amount_due"
        },
    )?
    .to_string();
    let attempts = integer(invoice, "attempt_count")?.to_string();
    let tenants = rows(
        &mut conn,
        "SELECT jsonb_build_object('id',id) FROM tenants WHERE stripe_customer_id=$1 ORDER BY id LIMIT 2 FOR SHARE",
        &[Some(&customer)],
    )?;
    let tenant = match tenants.as_slice() {
        [] => None,
        [t] => text(t, "id")?,
        _ => return Err(Error::Conflict),
    };
    one(&mut conn,"WITH added AS (INSERT INTO stripe_invoice_receipts(event_id,invoice_id,customer_id,tenant_id,event_type,amount_cents,currency,attempt_count,recorded_at) VALUES ($1,$2,$3,$4,$5,$6::bigint,$7,$8::bigint,$9::timestamptz) RETURNING event_id) SELECT to_jsonb(added) FROM added",&[Some(event_id),Some(&id),Some(&customer),tenant,Some(kind),Some(&amount),Some(currency),Some(&attempts),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    one(&mut conn,"WITH changed AS (UPDATE stripe_webhook_inbox SET status='completed',completed_at=$2::timestamptz WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Applied::Recorded)
}
