//! Durable claims for tenant-wide Stripe billing changes. Internal storage API:
//! the caller must authenticate the owner, authorize billing access, and validate
//! request/response data with the Stripe adapter before using these operations.
use super::{
    Session, Transaction,
    execution_claim::{Error, command, one, text},
    usage::Config,
};
use crate::{
    json::{self, Object, Value},
    timestamp::Timestamp,
};
#[derive(Clone, Copy)]
pub enum Kind {
    Customer,
    Checkout,
    Portal,
    Cancel,
    Change,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Customer => "customer",
            Self::Checkout => "checkout",
            Self::Portal => "portal",
            Self::Cancel => "cancel",
            Self::Change => "change",
        }
    }
}
pub struct Operation<'a> {
    pub id: &'a str,
    pub actor: &'a str,
    pub tenant: &'a str,
    pub kind: Kind,
    pub expected_subscription: Option<&'a str>,
    pub expected_customer: Option<&'a str>,
    pub request: &'a Object,
}
// No Debug: stored results may contain secret-bearing session URLs.
pub enum Claim {
    Acquired,
    Completed(Object),
    AlreadyAttempted,
}
fn begin(config: &Config) -> Result<Session, Error> {
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL statement_timeout='15s'", &[])
        .map_err(|_| Error::Unavailable)?;
    Ok(c)
}
fn owner(c: &mut Session, tenant: &str) -> Result<Object, Error> {
    one(c,"SELECT jsonb_build_object('customer',stripe_customer_id,'subscription',stripe_subscription_id) FROM tenants WHERE id=$1 FOR UPDATE",&[Some(tenant)])?.ok_or(Error::Forbidden)
}
fn validate(op: &Operation<'_>) -> Result<(), Error> {
    if op.id.is_empty()
        || op.id.len() > 255
        || !op
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || op.actor.is_empty()
        || op.tenant.is_empty()
        || json::encode(&Value::Object(op.request.clone())).len() > 65536
    {
        return Err(Error::Invalid);
    }
    if !matches!(op.kind, Kind::Customer) && op.expected_customer.is_none_or(str::is_empty) {
        return Err(Error::Invalid);
    }
    if matches!(op.kind, Kind::Cancel | Kind::Change)
        && op.expected_subscription.is_none_or(str::is_empty)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
/// Commit the claim before opening the remote connection. An existing running,
/// rejected or unknown operation never grants permission to send again.
pub fn claim(config: &Config, op: Operation<'_>, now: &Timestamp) -> Result<Claim, Error> {
    validate(&op)?;
    let mut c = begin(config)?;
    let tenant_row = owner(&mut c, op.tenant)?;
    let request = json::encode(&Value::Object(op.request.clone()));
    if let Some(row) = one(
        &mut c,
        "SELECT to_jsonb(o)||jsonb_build_object('same_request',request=$2::jsonb) FROM tenant_billing_operations o WHERE id=$1 FOR UPDATE",
        &[Some(op.id), Some(&request)],
    )? {
        return existing(&row, &op, &tenant_row);
    }
    if text(&tenant_row, "customer")? != op.expected_customer
        || text(&tenant_row, "subscription")? != op.expected_subscription
    {
        return Err(Error::Conflict);
    }
    if one(&mut c,"SELECT jsonb_build_object('id',id) FROM tenant_billing_operations WHERE tenant_id=$1 AND status IN ('running','unknown') LIMIT 1",&[Some(op.tenant)])?.is_some(){return Ok(Claim::AlreadyAttempted);}
    if matches!(op.kind,Kind::Customer) && one(&mut c,"SELECT jsonb_build_object('id',id) FROM tenant_billing_operations WHERE tenant_id=$1 AND kind='customer' AND expected_customer IS NOT DISTINCT FROM $2",&[Some(op.tenant),op.expected_customer])?.is_some(){return Ok(Claim::AlreadyAttempted);}
    one(&mut c,"WITH added AS (INSERT INTO tenant_billing_operations(id,actor_id,tenant_id,kind,request,expected_customer,expected_subscription,status,created_at,updated_at) VALUES ($1,$2,$3,$4,$5::jsonb,$6,$7,'running',$8::timestamptz,$8::timestamptz) RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(op.id),Some(op.actor),Some(op.tenant),Some(op.kind.name()),Some(&request),op.expected_customer,op.expected_subscription,Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Claim::Acquired)
}
fn existing(row: &Object, op: &Operation<'_>, tenant: &Object) -> Result<Claim, Error> {
    if text(row, "actor_id")? != Some(op.actor) || text(row, "tenant_id")? != Some(op.tenant) {
        return Err(Error::Forbidden);
    }
    if text(row, "kind")? != Some(op.kind.name())
        || text(row, "expected_customer")? != op.expected_customer
        || text(row, "expected_subscription")? != op.expected_subscription
        || row.get("same_request") != Some(&Value::Bool(true))
    {
        return Err(Error::Conflict);
    }
    if text(row, "status")? == Some("completed") {
        let Some(Value::Object(result)) = row.get("result") else {
            return Err(Error::Unavailable);
        };
        let expected = if matches!(op.kind, Kind::Customer) {
            text(result, "id")?
        } else {
            op.expected_customer
        };
        if text(tenant, "customer")? != expected
            || text(tenant, "subscription")? != op.expected_subscription
        {
            return Err(Error::Conflict);
        }
        Ok(Claim::Completed(result.clone()))
    } else {
        Ok(Claim::AlreadyAttempted)
    }
}
/// Atomically link a newly created tenant customer and persist a validated success.
/// A changed owner/customer prevents returning a session to the wrong account.
pub fn complete(
    config: &Config,
    op: Operation<'_>,
    result: &Object,
    now: &Timestamp,
) -> Result<(), Error> {
    validate(&op)?;
    if json::encode(&Value::Object(result.clone())).len() > 65536 {
        return Err(Error::Invalid);
    }
    let mut c = begin(config)?;
    let tenant_row = owner(&mut c, op.tenant)?;
    let request = json::encode(&Value::Object(op.request.clone()));
    let row=one(&mut c,"SELECT to_jsonb(o)||jsonb_build_object('same_request',request=$2::jsonb) FROM tenant_billing_operations o WHERE id=$1 FOR UPDATE",&[Some(op.id),Some(&request)])?.ok_or(Error::Conflict)?;
    if let Claim::Completed(previous) = existing(&row, &op, &tenant_row)? {
        return if previous == *result {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    if text(&row, "status")? != Some("running")
        || text(&tenant_row, "customer")? != op.expected_customer
        || text(&tenant_row, "subscription")? != op.expected_subscription
    {
        return Err(Error::Conflict);
    }
    if matches!(op.kind, Kind::Customer) {
        let customer = text(result, "id")?.ok_or(Error::Invalid)?;
        if !customer.starts_with("cus_")
            || customer.len() <= 4
            || customer.len() > 255
            || !customer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(Error::Invalid);
        }
        one(&mut c,"WITH changed AS (UPDATE tenants SET stripe_customer_id=$2,updated_at=$3::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(op.tenant),Some(customer),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    }
    let response = json::encode(&Value::Object(result.clone()));
    one(&mut c,"WITH changed AS (UPDATE tenant_billing_operations SET status='completed',result=$2::jsonb,updated_at=$3::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(op.id),Some(&response),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
/// Record failure without granting a retry. Running rows left by a crashed
/// process are equally non-replayable; this update is for operational visibility.
pub fn failed(
    config: &Config,
    id: &str,
    actor: &str,
    tenant: &str,
    rejected: bool,
    now: &Timestamp,
) -> Result<(), Error> {
    let mut c = begin(config)?;
    owner(&mut c, tenant)?;
    one(&mut c,"WITH changed AS (UPDATE tenant_billing_operations SET status=$4,updated_at=$5::timestamptz WHERE id=$1 AND actor_id=$2 AND tenant_id=$3 AND status='running' RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(id),Some(actor),Some(tenant),Some(if rejected{"rejected"}else{"unknown"}),Some(&now.isoformat())])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
