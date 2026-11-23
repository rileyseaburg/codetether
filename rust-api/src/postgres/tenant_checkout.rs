//! Tenant checkout under live billing authorization and durable claims.
use super::{
    billing_portal,
    execution_claim::{Error, text},
    loop_http::Services,
    tenant_billing_operations::{self as operations, Claim, Kind, Operation},
};
use crate::{
    billing::stripe_sessions::{self, Session},
    http::client::LocalClient,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/billing/checkout";
pub struct Request<'a> {
    pub operation: &'a str,
    pub plan: &'a str,
    pub success_url: &'a str,
    pub cancel_url: &'a str,
    pub allowed_origins: &'a [&'a str],
}
pub fn price(plan: &str) -> Option<&'static str> {
    match plan.to_ascii_lowercase().as_str() {
        "pro" => Some("price_1SoawKE8yr4fu4JjkHQA2Y2c"),
        "enterprise" => Some("price_1SoawKE8yr4fu4Jj7iDEjsk6"),
        _ => None,
    }
}
use super::tenant_portal::{authorize, snapshot};
pub fn create(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
    now: &Timestamp,
    client: &LocalClient,
) -> Result<Session, Error> {
    create_with(
        services,
        identity,
        request,
        now,
        |key, customer, price, success, cancel| {
            stripe_sessions::tenant_checkout(client, key, customer, price, success, cancel)
        },
    )
}
pub fn create_with(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
    now: &Timestamp,
    send: impl FnOnce(&str, &str, &str, &str, &str) -> Result<Session, stripe_sessions::Error>,
) -> Result<Session, Error> {
    let owner = authorize(services, identity)?;
    let price = price(request.plan).ok_or(Error::Invalid)?;
    if !billing_portal::allowed(request.success_url, request.allowed_origins)
        || !billing_portal::allowed(request.cancel_url, request.allowed_origins)
    {
        return Err(Error::Invalid);
    }
    let original = snapshot(services, &owner.0)?;
    let customer = text(&original, "customer")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Conflict)?;
    let subscription = text(&original, "subscription")?;
    let body = Object::from([
        (
            "plan".into(),
            Value::String(request.plan.to_ascii_lowercase()),
        ),
        ("price".into(), Value::String(price.into())),
        (
            "success_url".into(),
            Value::String(request.success_url.into()),
        ),
        (
            "cancel_url".into(),
            Value::String(request.cancel_url.into()),
        ),
    ]);
    let op = || Operation {
        id: request.operation,
        actor: &owner.1,
        tenant: &owner.0,
        kind: Kind::Checkout,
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
    let response = match send(
        request.operation,
        customer,
        price,
        request.success_url,
        request.cancel_url,
    ) {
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
