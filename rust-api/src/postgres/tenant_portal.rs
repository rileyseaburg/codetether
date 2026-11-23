//! Tenant portal sessions under live billing authorization and durable claims.
use super::{
    Transaction, billing_portal,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
    queue_runs,
    tenant_billing_operations::{self as operations, Claim, Kind, Operation},
};
use crate::{
    billing::stripe_sessions::{self, Session},
    http::client::LocalClient,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/billing/portal";
pub(super) fn authorize(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
) -> Result<(String, String), Error> {
    queue_runs::authorize(identity, services, "billing:write").map_err(|r| {
        if r.status == 503 {
            Error::Unavailable
        } else {
            Error::Forbidden
        }
    })
}
pub(super) fn snapshot(services: &Services<'_>, tenant: &str) -> Result<Object, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"SELECT jsonb_build_object('customer',stripe_customer_id,'subscription',stripe_subscription_id) FROM tenants WHERE id=$1",&[Some(tenant)])?.ok_or(Error::Forbidden)
}
pub fn create(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: billing_portal::Request<'_>,
    now: &Timestamp,
    client: &LocalClient,
) -> Result<Session, Error> {
    create_with(services, identity, request, now, |key, customer, url| {
        stripe_sessions::portal(client, key, customer, url)
    })
}
pub fn create_with(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: billing_portal::Request<'_>,
    now: &Timestamp,
    send: impl FnOnce(&str, &str, &str) -> Result<Session, stripe_sessions::Error>,
) -> Result<Session, Error> {
    let owner = authorize(services, identity)?;
    if !billing_portal::allowed(request.return_url, request.allowed_origins) {
        return Err(Error::Invalid);
    }
    let original = snapshot(services, &owner.0)?;
    let customer = text(&original, "customer")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Conflict)?;
    let subscription = text(&original, "subscription")?;
    let body = Object::from([(
        "return_url".into(),
        Value::String(request.return_url.into()),
    )]);
    let op = || Operation {
        id: request.operation,
        actor: &owner.1,
        tenant: &owner.0,
        kind: Kind::Portal,
        expected_customer: Some(customer),
        expected_subscription: subscription,
        request: &body,
    };
    match operations::claim(services.database, op(), now)? {
        Claim::AlreadyAttempted => return Err(Error::Conflict),
        Claim::Completed(result) => {
            return Ok(Session {
                id: text(&result, "id")?.ok_or(Error::Unavailable)?.into(),
                url: text(&result, "url")?.ok_or(Error::Unavailable)?.into(),
            });
        }
        Claim::Acquired => {}
    }
    if authorize(services, identity)? != owner || snapshot(services, &owner.0)? != original {
        return Err(Error::Forbidden);
    }
    let response = match send(request.operation, customer, request.return_url) {
        Ok(session) => session,
        Err(error) => {
            operations::failed(
                services.database,
                request.operation,
                &owner.1,
                &owner.0,
                matches!(error, stripe_sessions::Error::Rejected(_)),
                now,
            )?;
            return Err(match error {
                stripe_sessions::Error::Invalid => Error::Invalid,
                stripe_sessions::Error::Rejected(_) => Error::Unavailable,
                stripe_sessions::Error::OutcomeUnknown => Error::OutcomeUnknown,
            });
        }
    };
    if authorize(services, identity)? != owner {
        return Err(Error::Forbidden);
    }
    let result = Object::from([
        ("id".into(), Value::String(response.id.clone())),
        ("url".into(), Value::String(response.url.clone())),
    ]);
    operations::complete(services.database, op(), &result, now)?;
    Ok(response)
}
