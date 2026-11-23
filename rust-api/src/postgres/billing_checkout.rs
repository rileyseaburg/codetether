//! Authorized subscription checkout, including durable first-customer creation.
use super::{
    Transaction, billing_portal,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
    stripe_creation::{self, Claim, Kind, Operation},
};
use crate::{
    billing::stripe_sessions::{self, Checkout, Session},
    http::client::LocalClient,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub struct Request<'a> {
    pub operation: &'a str,
    pub tier: &'a str,
    pub success_url: &'a str,
    pub cancel_url: &'a str,
    pub allowed_origins: &'a [&'a str],
}
pub trait Sender {
    fn customer(
        &mut self,
        key: &str,
        user: &str,
        email: &str,
        name: Option<&str>,
    ) -> Result<String, stripe_sessions::Error>;
    fn checkout(
        &mut self,
        key: &str,
        request: Checkout<'_>,
    ) -> Result<Session, stripe_sessions::Error>;
}
struct Remote<'a>(&'a LocalClient);
impl Sender for Remote<'_> {
    fn customer(
        &mut self,
        key: &str,
        user: &str,
        email: &str,
        name: Option<&str>,
    ) -> Result<String, stripe_sessions::Error> {
        stripe_sessions::customer(self.0, key, user, email, name)
    }
    fn checkout(
        &mut self,
        key: &str,
        request: Checkout<'_>,
    ) -> Result<Session, stripe_sessions::Error> {
        stripe_sessions::checkout(self.0, key, request)
    }
}
fn profile(services: &Services<'_>, owner: &(String, String), tier: &str) -> Result<Object, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"SELECT jsonb_build_object('customer',u.stripe_customer_id,'email',u.email,'name',trim(concat_ws(' ',u.first_name,u.last_name)),'price',(SELECT price_id FROM stripe_price_map WHERE tier_id=$3 AND is_active=true ORDER BY price_id LIMIT 1)) FROM users u WHERE u.id=$1 AND u.tenant_id=$2 AND u.status='active'",&[Some(&owner.0),Some(&owner.1),Some(tier)])?.ok_or(Error::Forbidden)
}
fn fail(
    services: &Services<'_>,
    op: Operation<'_>,
    error: stripe_sessions::Error,
    now: &Timestamp,
) -> Result<Session, Error> {
    stripe_creation::failed(
        services.database,
        op.id,
        op.user,
        op.tenant,
        matches!(error, stripe_sessions::Error::Rejected(_)),
        now,
    )?;
    Err(match error {
        stripe_sessions::Error::Invalid => Error::Invalid,
        stripe_sessions::Error::Rejected(_) => Error::Unavailable,
        stripe_sessions::Error::OutcomeUnknown => Error::OutcomeUnknown,
    })
}
pub fn create(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
    now: &Timestamp,
    client: &LocalClient,
) -> Result<Session, Error> {
    create_with(services, identity, request, now, &mut Remote(client))
}
pub fn create_with(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
    now: &Timestamp,
    sender: &mut impl Sender,
) -> Result<Session, Error> {
    let owner = billing_portal::subject(services, identity)?;
    if !matches!(request.tier, "pro" | "agency")
        || !billing_portal::allowed(request.success_url, request.allowed_origins)
        || !billing_portal::allowed(request.cancel_url, request.allowed_origins)
    {
        return Err(Error::Invalid);
    }
    // Validate the caller's checkout key before creating a customer.
    if request.operation.is_empty()
        || request.operation.len() > 255
        || !request
            .operation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let original = profile(services, &owner, request.tier)?;
    let price = text(&original, "price")?.ok_or(Error::Conflict)?.to_owned();
    let verify = || -> Result<(), Error> {
        if billing_portal::subject(services, identity)? != owner {
            Err(Error::Forbidden)
        } else {
            Ok(())
        }
    };
    let customer = match text(&original, "customer")?.filter(|s| !s.is_empty()) {
        Some(customer) => customer.to_owned(),
        None => {
            let email = text(&original, "email")?.ok_or(Error::Invalid)?;
            let name = text(&original, "name")?.filter(|s| !s.is_empty());
            let key = format!(
                "customer-{}",
                crate::hash::sha256(owner.0.as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            let snapshot = Object::from([
                ("email".into(), Value::String(email.into())),
                (
                    "name".into(),
                    name.map(|s| Value::String(s.into())).unwrap_or(Value::Null),
                ),
            ]);
            let op = || Operation {
                id: &key,
                user: &owner.0,
                tenant: &owner.1,
                kind: Kind::Customer,
                expected_customer: None,
                request: &snapshot,
            };
            match stripe_creation::claim(services.database, op(), now)? {
                Claim::AlreadyAttempted => return Err(Error::Conflict),
                Claim::Completed(result) => {
                    text(&result, "id")?.ok_or(Error::Unavailable)?.to_owned()
                }
                Claim::Acquired => {
                    verify()?;
                    if profile(services, &owner, request.tier)? != original {
                        return Err(Error::Conflict);
                    }
                    let customer = match sender.customer(&key, &owner.0, email, name) {
                        Ok(c) => c,
                        Err(e) => return fail(services, op(), e, now),
                    };
                    verify()?;
                    if profile(services, &owner, request.tier)? != original {
                        return Err(Error::Conflict);
                    }
                    let result = Object::from([("id".into(), Value::String(customer.clone()))]);
                    stripe_creation::complete(services.database, op(), &result, now)?;
                    customer
                }
            }
        }
    };
    let snapshot = Object::from([
        ("tier".into(), Value::String(request.tier.into())),
        ("price".into(), Value::String(price.clone())),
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
        user: &owner.0,
        tenant: &owner.1,
        kind: Kind::Checkout,
        expected_customer: Some(&customer),
        request: &snapshot,
    };
    verify()?;
    match stripe_creation::claim(services.database, op(), now)? {
        Claim::AlreadyAttempted => return Err(Error::Conflict),
        Claim::Completed(result) => {
            return Ok(Session {
                id: text(&result, "id")?.ok_or(Error::Unavailable)?.into(),
                url: text(&result, "url")?.ok_or(Error::Unavailable)?.into(),
            });
        }
        Claim::Acquired => {}
    }
    verify()?;
    let current = profile(services, &owner, request.tier)?;
    if text(&current, "customer")? != Some(&customer) || text(&current, "price")? != Some(&price) {
        return Err(Error::Conflict);
    }
    let session = match sender.checkout(
        request.operation,
        Checkout {
            customer: &customer,
            user: &owner.0,
            price: &price,
            success_url: request.success_url,
            cancel_url: request.cancel_url,
        },
    ) {
        Ok(s) => s,
        Err(e) => return fail(services, op(), e, now),
    };
    verify()?;
    let result = Object::from([
        ("id".into(), Value::String(session.id.clone())),
        ("url".into(), Value::String(session.url.clone())),
    ]);
    stripe_creation::complete(services.database, op(), &result, now)?;
    Ok(session)
}
