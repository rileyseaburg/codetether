//! Tenant customer setup using live identity and durable Stripe creation claims.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    tenant_billing_operations::{self as operations, Claim, Kind, Operation},
    tenant_portal::authorize,
};
use crate::{
    billing::stripe_sessions,
    http::{Request, Response, client::LocalClient},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/billing/setup";
fn profile(services: &Services<'_>, tenant: &str) -> Result<Object, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"SELECT jsonb_build_object('customer',stripe_customer_id,'subscription',stripe_subscription_id,'name',display_name) FROM tenants WHERE id=$1",&[Some(tenant)])?.ok_or(Error::Forbidden)
}
fn response(customer: &str, payment: bool) -> Value {
    Value::Object(Object::from([
        ("customer_id".into(), Value::String(customer.into())),
        ("has_payment_method".into(), Value::Bool(payment)),
    ]))
}
pub fn setup(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    now: &Timestamp,
    client: &LocalClient,
) -> Result<Value, Error> {
    let owner = authorize(services, identity)?;
    let original = profile(services, &owner.0)?;
    let claims = identity.verify().map_err(|_| Error::Forbidden)?;
    let verify = || -> Result<(), Error> {
        if authorize(services, identity)? != owner
            || profile(services, &owner.0)? != original
            || identity.verify().map_err(|_| Error::Forbidden)? != claims
        {
            return Err(Error::Forbidden);
        }
        Ok(())
    };
    let customer = text(&original, "customer")?;
    if let Some(customer) = customer.filter(|s| !s.is_empty()) {
        let found = stripe_sessions::tenant_customer(client, customer, &owner.0)
            .map_err(|_| Error::Unavailable)?;
        verify()?;
        if let Some(payment) = found {
            return Ok(response(customer, payment));
        }
    }
    let email = text(&claims, "email")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid)?;
    let name = text(&original, "name")?
        .filter(|s| !s.is_empty())
        .or(text(&claims, "name")?.filter(|s| !s.is_empty()));
    let body = Object::from([
        ("email".into(), Value::String(email.into())),
        (
            "name".into(),
            name.map(|s| Value::String(s.into())).unwrap_or(Value::Null),
        ),
    ]);
    // One key per tenant/customer state, including explicit replacement of a deleted customer.
    let key = format!(
        "tenant-customer-{}",
        crate::hash::sha256(format!("{}\n{}", owner.0, customer.unwrap_or("")).as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let subscription = text(&original, "subscription")?;
    let op = || Operation {
        id: &key,
        actor: &owner.1,
        tenant: &owner.0,
        kind: Kind::Customer,
        expected_customer: customer,
        expected_subscription: subscription,
        request: &body,
    };
    match operations::claim(services.database, op(), now)? {
        Claim::AlreadyAttempted => return Err(Error::Conflict),
        Claim::Completed(result) => {
            return Ok(response(
                text(&result, "id")?.ok_or(Error::Unavailable)?,
                false,
            ));
        }
        Claim::Acquired => {}
    }
    verify()?;
    let created = match stripe_sessions::create_tenant_customer(client, &key, &owner.0, email, name)
    {
        Ok(id) => id,
        Err(error) => {
            operations::failed(
                services.database,
                &key,
                &owner.1,
                &owner.0,
                matches!(error, stripe_sessions::Error::Rejected(_)),
                now,
            )?;
            return Err(match error {
                stripe_sessions::Error::Invalid => Error::Invalid,
                _ => Error::OutcomeUnknown,
            });
        }
    };
    verify()?;
    operations::complete(
        services.database,
        op(),
        &Object::from([("id".into(), Value::String(created.clone()))]),
        now,
    )?;
    Ok(response(&created, false))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    client: Option<&LocalClient>,
) -> Response {
    if let Err(error) = authorize(&services, identity) {
        return failure(
            if error == Error::Unavailable {
                503
            } else {
                403
            },
            "billing_denied",
        );
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target != PATH || (!request.body.is_empty() && request.body != b"{}") {
        return failure(422, "invalid_setup_request");
    }
    let Some(client) = client else {
        return failure(503, "tenant_billing_not_configured");
    };
    match setup(&services, identity, now, client) {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(error) => failure(
            match error {
                Error::Invalid => 422,
                Error::Forbidden => 403,
                Error::Conflict => 409,
                _ => 503,
            },
            "billing_setup_failed",
        ),
    }
}
