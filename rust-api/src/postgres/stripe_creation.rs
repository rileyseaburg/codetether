//! Durable claims for Stripe customer and session creation. Internal storage API:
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
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Customer => "customer",
            Self::Checkout => "checkout",
            Self::Portal => "portal",
        }
    }
}
pub struct Operation<'a> {
    pub id: &'a str,
    pub user: &'a str,
    pub tenant: &'a str,
    pub kind: Kind,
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
fn owner(c: &mut Session, user: &str, tenant: &str) -> Result<Object, Error> {
    one(c,"SELECT jsonb_build_object('customer',stripe_customer_id) FROM users WHERE id=$1 AND tenant_id=$2 AND status='active' FOR UPDATE",&[Some(user),Some(tenant)])?.ok_or(Error::Forbidden)
}
fn validate(op: &Operation<'_>) -> Result<(), Error> {
    if op.id.is_empty()
        || op.id.len() > 255
        || !op
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || op.user.is_empty()
        || op.tenant.is_empty()
        || json::encode(&Value::Object(op.request.clone())).len() > 65536
    {
        return Err(Error::Invalid);
    }
    match op.kind {
        Kind::Customer if op.expected_customer.is_some() => Err(Error::Invalid),
        Kind::Checkout | Kind::Portal if op.expected_customer.is_none_or(str::is_empty) => {
            Err(Error::Invalid)
        }
        _ => Ok(()),
    }
}
/// Commit the claim before opening the remote connection. An existing running,
/// rejected or unknown operation never grants permission to send again.
pub fn claim(config: &Config, op: Operation<'_>, now: &Timestamp) -> Result<Claim, Error> {
    validate(&op)?;
    let mut c = begin(config)?;
    let user = owner(&mut c, op.user, op.tenant)?;
    let request = json::encode(&Value::Object(op.request.clone()));
    if let Some(row) = one(
        &mut c,
        "SELECT to_jsonb(o)||jsonb_build_object('same_request',request=$2::jsonb) FROM stripe_creation_operations o WHERE id=$1 FOR UPDATE",
        &[Some(op.id), Some(&request)],
    )? {
        return existing(&row, &op, text(&user, "customer")?);
    }
    if text(&user, "customer")? != op.expected_customer {
        return Err(Error::Conflict);
    }
    if matches!(op.kind,Kind::Customer) && one(&mut c,"SELECT jsonb_build_object('id',id) FROM stripe_creation_operations WHERE user_id=$1 AND kind='customer'",&[Some(op.user)])?.is_some(){return Ok(Claim::AlreadyAttempted);}
    one(&mut c,"WITH added AS (INSERT INTO stripe_creation_operations(id,user_id,tenant_id,kind,request,expected_customer,status,created_at,updated_at) VALUES ($1,$2,$3,$4,$5::jsonb,$6,'running',$7::timestamptz,$7::timestamptz) RETURNING id) SELECT to_jsonb(added) FROM added",&[Some(op.id),Some(op.user),Some(op.tenant),Some(op.kind.name()),Some(&request),op.expected_customer,Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(Claim::Acquired)
}
fn existing(row: &Object, op: &Operation<'_>, customer: Option<&str>) -> Result<Claim, Error> {
    if text(row, "user_id")? != Some(op.user) || text(row, "tenant_id")? != Some(op.tenant) {
        return Err(Error::Forbidden);
    }
    if text(row, "kind")? != Some(op.kind.name())
        || text(row, "expected_customer")? != op.expected_customer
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
        if customer != expected {
            return Err(Error::Conflict);
        }
        Ok(Claim::Completed(result.clone()))
    } else {
        Ok(Claim::AlreadyAttempted)
    }
}
/// Atomically link a newly created customer and persist a validated success.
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
    let user = owner(&mut c, op.user, op.tenant)?;
    let request = json::encode(&Value::Object(op.request.clone()));
    let row=one(&mut c,"SELECT to_jsonb(o)||jsonb_build_object('same_request',request=$2::jsonb) FROM stripe_creation_operations o WHERE id=$1 FOR UPDATE",&[Some(op.id),Some(&request)])?.ok_or(Error::Conflict)?;
    if let Claim::Completed(previous) = existing(&row, &op, text(&user, "customer")?)? {
        return if previous == *result {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    if text(&row, "status")? != Some("running") || text(&user, "customer")? != op.expected_customer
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
        one(&mut c,"WITH changed AS (UPDATE users SET stripe_customer_id=$2,updated_at=$3::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(op.user),Some(customer),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    }
    let response = json::encode(&Value::Object(result.clone()));
    one(&mut c,"WITH changed AS (UPDATE stripe_creation_operations SET status='completed',result=$2::jsonb,updated_at=$3::timestamptz WHERE id=$1 RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(op.id),Some(&response),Some(&now.isoformat())])?.ok_or(Error::Unavailable)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
/// Record failure without granting a retry. Running rows left by a crashed
/// process are equally non-replayable; this update is for operational visibility.
pub fn failed(
    config: &Config,
    id: &str,
    user: &str,
    tenant: &str,
    rejected: bool,
    now: &Timestamp,
) -> Result<(), Error> {
    let mut c = begin(config)?;
    owner(&mut c, user, tenant)?;
    one(&mut c,"WITH changed AS (UPDATE stripe_creation_operations SET status=$4,updated_at=$5::timestamptz WHERE id=$1 AND user_id=$2 AND tenant_id=$3 AND status='running' RETURNING id) SELECT to_jsonb(changed) FROM changed",&[Some(id),Some(user),Some(tenant),Some(if rejected{"rejected"}else{"unknown"}),Some(&now.isoformat())])?.ok_or(Error::Conflict)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)
}
