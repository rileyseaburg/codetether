//! Self-service billing portal creation with live authorization and durable claims.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    loop_http::Services,
    stripe_creation::{self, Claim, Kind, Operation},
};
use crate::{
    billing::stripe_sessions::{self, Session},
    http::client::LocalClient,
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
pub struct Request<'a> {
    pub operation: &'a str,
    pub return_url: &'a str,
    pub allowed_origins: &'a [&'a str],
}
pub(super) fn subject(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
) -> Result<(String, String), Error> {
    subject_for(services, identity, "billing:write")
}
pub(super) fn subject_for(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    permission: &str,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(&user, permission, &Object::new(), services.roles)
        .map_err(|_| Error::Forbidden)?;
    let Some(Value::Object(who)) = input.get("user") else {
        return Err(Error::Forbidden);
    };
    let uid = text(who, "user_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let tenant = text(who, "tenant_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let resource = Object::from([
        ("type".into(), Value::String("user_billing".into())),
        ("owner_id".into(), Value::String(uid.into())),
        ("tenant_id".into(), Value::String(tenant.into())),
    ]);
    let input =
        build_input(&user, permission, &resource, services.roles).map_err(|_| Error::Forbidden)?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok((uid.into(), tenant.into()))
}
fn customer(services: &Services<'_>, user: &str, tenant: &str) -> Result<String, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let row=one(&mut c,"SELECT jsonb_build_object('customer',stripe_customer_id) FROM users WHERE id=$1 AND tenant_id=$2 AND status='active'",&[Some(user),Some(tenant)])?.ok_or(Error::Forbidden)?;
    Ok(text(&row, "customer")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Conflict)?
        .into())
}
pub(super) fn allowed(url: &str, origins: &[&str]) -> bool {
    if url.len() > 4096
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains('\\')
    {
        return false;
    }
    origins.iter().any(|origin| {
        let Some(host) = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"))
        else {
            return false;
        };
        !host.is_empty()
            && !host.contains(['/', '?', '#', '@', '\\'])
            && !host.chars().any(|c| c.is_control() || c.is_whitespace())
            && url
                .strip_prefix(origin)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
    })
}
pub fn create(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
    now: &Timestamp,
    client: &LocalClient,
) -> Result<Session, Error> {
    create_with(services, identity, request, now, |key, customer, url| {
        stripe_sessions::portal(client, key, customer, url)
    })
}
/// Injection seam for the trusted Stripe adapter, never caller-supplied JSON.
pub fn create_with(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    request: Request<'_>,
    now: &Timestamp,
    send: impl FnOnce(&str, &str, &str) -> Result<Session, stripe_sessions::Error>,
) -> Result<Session, Error> {
    let owner = subject(services, identity)?;
    if !allowed(request.return_url, request.allowed_origins) {
        return Err(Error::Invalid);
    }
    let customer_id = customer(services, &owner.0, &owner.1)?;
    let snapshot = Object::from([(
        "return_url".into(),
        Value::String(request.return_url.into()),
    )]);
    let operation = || Operation {
        id: request.operation,
        user: &owner.0,
        tenant: &owner.1,
        kind: Kind::Portal,
        expected_customer: Some(&customer_id),
        request: &snapshot,
    };
    match stripe_creation::claim(services.database, operation(), now)? {
        Claim::AlreadyAttempted => return Err(Error::Conflict),
        Claim::Completed(result) => return session(&result),
        Claim::Acquired => {}
    }
    // Reverify after claim commit, before any remote operation.
    if subject(services, identity)? != owner
        || customer(services, &owner.0, &owner.1)? != customer_id
    {
        return Err(Error::Forbidden);
    }
    let response = match send(request.operation, &customer_id, request.return_url) {
        Ok(response) => response,
        Err(error) => {
            stripe_creation::failed(
                services.database,
                request.operation,
                &owner.0,
                &owner.1,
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
    if subject(services, identity)? != owner {
        return Err(Error::Forbidden);
    }
    let result = Object::from([
        ("id".into(), Value::String(response.id.clone())),
        ("url".into(), Value::String(response.url.clone())),
    ]);
    stripe_creation::complete(services.database, operation(), &result, now)?;
    Ok(response)
}
fn session(result: &Object) -> Result<Session, Error> {
    Ok(Session {
        id: text(result, "id")?.ok_or(Error::Unavailable)?.into(),
        url: text(result, "url")?.ok_or(Error::Unavailable)?.into(),
    })
}
#[cfg(test)]
mod tests {
    #[test]
    fn exact_return_origin() {
        let origins = ["https://app.example", "http://192.168.50.101:3004"];
        for url in [
            "https://app.example/account",
            "https://app.example?x=1",
            "http://192.168.50.101:3004/",
        ] {
            assert!(super::allowed(url, &origins));
        }
        for url in [
            "https://app.example.evil/",
            "https://app.example@evil/",
            "https://app.example\\evil/",
            "javascript:alert(1)",
            "https://app.example/\n",
        ] {
            assert!(!super::allowed(url, &origins));
        }
    }
}
