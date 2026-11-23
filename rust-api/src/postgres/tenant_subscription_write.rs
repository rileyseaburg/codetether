//! Tenant subscription mutations with durable claims and live ownership checks.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
    tenant_billing_operations::{self as operations, Claim, Kind, Operation},
    tenant_portal::authorize,
};
use crate::{
    billing::{
        stripe_sessions,
        subscription::{self, Mutation},
    },
    http::{Request, Response, client::LocalClient},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const CANCEL: &str = "/v1/billing/subscription/cancel";
pub const CHANGE: &str = "/v1/billing/subscription/change";
fn snapshot(services: &Services<'_>, tenant: &str) -> Result<Object, Error> {
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    one(&mut c,"SELECT jsonb_build_object('customer',stripe_customer_id,'subscription',stripe_subscription_id,'plan',COALESCE(plan,'free')) FROM tenants WHERE id=$1",&[Some(tenant)])?.ok_or(Error::Forbidden)
}
pub fn apply(
    services: &Services<'_>,
    identity: &impl IdentityVerifier,
    key: &str,
    change: Mutation<'_>,
    now: &Timestamp,
    client: &LocalClient,
) -> Result<Value, Error> {
    let owner = authorize(services, identity)?;
    let original = snapshot(services, &owner.0)?;
    let customer = text(&original, "customer")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Conflict)?;
    let sub = text(&original, "subscription")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Conflict)?;
    let plan = text(&original, "plan")?.ok_or(Error::Unavailable)?;
    let (kind, body) = match change {
        Mutation::Cancel { at_period_end } => (
            Kind::Cancel,
            Object::from([("at_period_end".into(), Value::Bool(at_period_end))]),
        ),
        Mutation::Change { price } => (
            Kind::Change,
            Object::from([("price".into(), Value::String(price.into()))]),
        ),
    };
    let op = || Operation {
        id: key,
        actor: &owner.1,
        tenant: &owner.0,
        kind,
        expected_customer: Some(customer),
        expected_subscription: Some(sub),
        request: &body,
    };
    match operations::claim(services.database, op(), now)? {
        Claim::AlreadyAttempted => return Err(Error::Conflict),
        Claim::Completed(result) => return Ok(Value::Object(result)),
        Claim::Acquired => {}
    }
    let verify = || -> Result<(), Error> {
        if authorize(services, identity)? != owner || snapshot(services, &owner.0)? != original {
            Err(Error::Forbidden)
        } else {
            Ok(())
        }
    };
    verify()?;
    let remote = match subscription::prepare(client, sub, customer) {
        Ok(remote) => remote,
        Err(_) => {
            operations::failed(services.database, key, &owner.1, &owner.0, true, now)?;
            return Err(Error::Unavailable);
        }
    };
    verify()?;
    let result = match subscription::mutate(client, key, &remote, change, plan) {
        Ok(Value::Object(result)) => result,
        Ok(_) => return Err(Error::OutcomeUnknown),
        Err(error) => {
            operations::failed(
                services.database,
                key,
                &owner.1,
                &owner.0,
                matches!(
                    error,
                    stripe_sessions::Error::Rejected(_) | stripe_sessions::Error::Invalid
                ),
                now,
            )?;
            return Err(Error::OutcomeUnknown);
        }
    };
    verify()?;
    operations::complete(services.database, op(), &result, now)?;
    Ok(Value::Object(result))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    client: Option<&LocalClient>,
) -> Response {
    if let Err(e) = authorize(&services, identity) {
        return failure(
            if e == Error::Unavailable { 503 } else { 403 },
            "billing_denied",
        );
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target != request.path() || request.body.len() > 16384 {
        return failure(422, "invalid_subscription_request");
    }
    let Some(Value::Object(body)) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    else {
        return failure(422, "invalid_subscription_request");
    };
    let change = match request.path() {
        CANCEL => {
            if body.keys().any(|k| k != "at_period_end") {
                return failure(422, "invalid_subscription_request");
            }
            let at_period_end = match body.get("at_period_end") {
                None => true,
                Some(Value::Bool(b)) => *b,
                _ => return failure(422, "invalid_subscription_request"),
            };
            Mutation::Cancel { at_period_end }
        }
        CHANGE => {
            if body.len() != 1 {
                return failure(422, "invalid_subscription_request");
            }
            let Some(Value::String(plan)) = body.get("new_plan") else {
                return failure(422, "invalid_subscription_request");
            };
            let Some(price) = super::tenant_checkout::price(plan) else {
                return failure(400, "plan_not_purchasable");
            };
            Mutation::Change { price }
        }
        _ => return failure(404, "not_found"),
    };
    let headers = request.header_values("Idempotency-Key").collect::<Vec<_>>();
    let key = match headers.as_slice() {
        [] => match crate::ids::Uuid::generate() {
            Ok(key) => key.hyphenated(),
            Err(_) => return failure(503, "random_unavailable"),
        },
        [bytes] => match std::str::from_utf8(bytes) {
            Ok(key) => key.to_owned(),
            Err(_) => return failure(422, "invalid_operation_key"),
        },
        _ => return failure(422, "invalid_operation_key"),
    };
    let Some(client) = client else {
        return failure(503, "tenant_billing_not_configured");
    };
    let mut response = match apply(&services, identity, &key, change, now, client) {
        Ok(value) => no_store(Response::json(200, &value)),
        Err(e) => failure(
            match e {
                Error::Invalid => 422,
                Error::Forbidden => 403,
                Error::Conflict => 409,
                _ => 503,
            },
            "subscription_mutation_failed",
        ),
    };
    if !key.is_empty()
        && key.len() <= 255
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        response.headers.push(("Idempotency-Key".into(), key));
    }
    response
}
