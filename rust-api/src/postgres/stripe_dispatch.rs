//! Internal dispatch of authenticated inbox events. Each stage owns its durable
//! transaction; finalization checks current ownership and pending instance work.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    stripe_invoice, stripe_processing, tenant_subscription,
    usage::Config,
    user_checkout,
};
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Missing,
    Duplicate,
    PendingOwnership,
    PendingActions,
    Completed,
    Ignored,
}
fn read(config: &Config, event_id: &str) -> Result<Option<Object>, Error> {
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    one(
        &mut conn,
        "SELECT jsonb_build_object('type',event_type,'status',status) FROM stripe_webhook_inbox WHERE event_id=$1",
        &[Some(event_id)],
    )
}
/// This is a trusted service entry point, not an unauthenticated HTTP API.
/// Stage errors propagate without claiming overall completion. Re-running uses
/// the stage receipts, so partial progress survives failure of a later stage.
pub fn process(
    config: &Config,
    event_id: &str,
    now: &Timestamp,
    scaling_enabled: bool,
    lookup: impl FnOnce(&str) -> Result<Object, Error>,
) -> Result<Outcome, Error> {
    process_checked(config, event_id, now, scaling_enabled, lookup, || Ok(()))
}
pub fn process_checked(
    config: &Config,
    event_id: &str,
    now: &Timestamp,
    scaling_enabled: bool,
    lookup: impl FnOnce(&str) -> Result<Object, Error>,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<Outcome, Error> {
    if event_id.is_empty()
        || event_id.len() > 255
        || !event_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Error::Invalid);
    }
    check()?;
    let Some(row) = read(config, event_id)? else {
        return Ok(Outcome::Missing);
    };
    if text(&row, "status")? == Some("completed") {
        return Ok(Outcome::Duplicate);
    }
    let kind = text(&row, "type")?.ok_or(Error::Invalid)?;
    let supported = match kind {
        "customer.subscription.created"
        | "customer.subscription.updated"
        | "customer.subscription.deleted" => {
            stripe_processing::process_user(config, event_id, now)?;
            check()?;
            tenant_subscription::process(config, event_id, now, scaling_enabled)?;
            true
        }
        "checkout.session.completed" => {
            user_checkout::process(config, event_id, now, lookup)?;
            check()?;
            tenant_subscription::process(config, event_id, now, scaling_enabled)?;
            true
        }
        "invoice.paid" | "invoice.payment_failed" => {
            return match stripe_invoice::process(config, event_id, now)? {
                stripe_invoice::Applied::Recorded => Ok(Outcome::Completed),
                stripe_invoice::Applied::Duplicate => Ok(Outcome::Duplicate),
                stripe_invoice::Applied::Missing => Ok(Outcome::Missing),
                _ => Err(Error::Conflict),
            };
        }
        _ => false,
    };
    check()?;
    finalize(config, event_id, kind, supported, now)
}
fn finalize(
    config: &Config,
    event_id: &str,
    kind: &str,
    supported: bool,
    now: &Timestamp,
) -> Result<Outcome, Error> {
    let mut conn = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut conn, "BEGIN", Transaction::InTransaction)?;
    conn.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let Some(row) = one(
        &mut conn,
        "SELECT jsonb_build_object('type',event_type,'status',status,'payload',payload,'user_done',user_processed_at IS NOT NULL,'tenant_done',tenant_processed_at IS NOT NULL) FROM stripe_webhook_inbox WHERE event_id=$1 AND octet_length(payload::text)<=2097152 FOR UPDATE",
        &[Some(event_id)],
    )?
    else {
        return Ok(Outcome::Missing);
    };
    if text(&row, "status")? == Some("completed") {
        return Ok(Outcome::Duplicate);
    }
    if text(&row, "type")? != Some(kind) {
        return Err(Error::Conflict);
    }
    let user_done = row.get("user_done") == Some(&Value::Bool(true));
    let tenant_done = row.get("tenant_done") == Some(&Value::Bool(true));
    if supported {
        if !user_done && !tenant_done {
            return Ok(Outcome::PendingOwnership);
        }
        if !user_done || !tenant_done {
            let Some(Value::Object(payload)) = row.get("payload") else {
                return Err(Error::Invalid);
            };
            let Some(Value::Object(data)) = payload.get("data") else {
                return Err(Error::Invalid);
            };
            let Some(Value::Object(object)) = data.get("object") else {
                return Err(Error::Invalid);
            };
            let customer = match object.get("customer") {
                Some(Value::String(s)) => s.as_str(),
                Some(Value::Object(o)) => text(o, "id")?.ok_or(Error::Invalid)?,
                _ => return Err(Error::Invalid),
            };
            let checkout = kind == "checkout.session.completed";
            let reference = if checkout {
                text(object, "client_reference_id")?
            } else {
                None
            };
            let email = if checkout {
                text(object, "customer_email")?.map(str::to_lowercase)
            } else {
                None
            };
            let owners=one(&mut conn,"SELECT jsonb_build_object('user_exists',EXISTS(SELECT 1 FROM users WHERE stripe_customer_id=$1 OR id=$2 OR email=$3),'tenant_exists',EXISTS(SELECT 1 FROM tenants WHERE stripe_customer_id=$1 OR id=$2))",&[Some(customer),reference,email.as_deref()])?.ok_or(Error::Unavailable)?;
            if !user_done && owners.get("user_exists") == Some(&Value::Bool(true))
                || !tenant_done && owners.get("tenant_exists") == Some(&Value::Bool(true))
            {
                return Ok(Outcome::PendingOwnership);
            }
        }
        let actions=one(&mut conn,"SELECT jsonb_build_object('pending',EXISTS(SELECT 1 FROM stripe_instance_actions WHERE event_id=$1 AND status<>'completed'))",&[Some(event_id)])?.ok_or(Error::Unavailable)?;
        if actions.get("pending") == Some(&Value::Bool(true)) {
            return Ok(Outcome::PendingActions);
        }
    }
    let mut result = Object::new();
    result.insert(
        "outcome".into(),
        Value::String(if supported { "processed" } else { "ignored" }.into()),
    );
    result.insert("user_applied".into(), Value::Bool(user_done));
    result.insert("tenant_applied".into(), Value::Bool(tenant_done));
    one(&mut conn,"WITH changed AS (UPDATE stripe_webhook_inbox SET status='completed',completed_at=$2::timestamptz,processing_result=$3::jsonb WHERE event_id=$1 RETURNING event_id) SELECT to_jsonb(changed) FROM changed",&[Some(event_id),Some(&now.isoformat()),Some(&json::encode(&Value::Object(result)))])?.ok_or(Error::Unavailable)?;
    command(&mut conn, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(if supported {
        Outcome::Completed
    } else {
        Outcome::Ignored
    })
}
