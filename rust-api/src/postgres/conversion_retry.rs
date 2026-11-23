//! Bounded administrator-triggered delivery of previously unattempted conversions.
use super::{
    Transaction,
    conversion_delivery::{self, LocalMarketing, Outcome, Sender, Target},
    execution_claim::{Error, command, rows, text},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/proactive/conversions/retry";

pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
) -> Response {
    handle_with(request, identity, services, now, || {
        let address = std::env::var("CODETETHER_MARKETING_GATEWAY_ADDR")
            .ok()?
            .parse::<std::net::SocketAddr>()
            .ok()?;
        if address.port() == 0 {
            return None;
        }
        let token = std::env::var("CODETETHER_MARKETING_GATEWAY_TOKEN").ok()?;
        Some(LocalMarketing(
            LocalClient::new(address, std::time::Duration::from_secs(15))
                .ok()?
                .with_bearer(&token)
                .ok()?,
        ))
    })
}

/// Factory is invoked only after authorization and request validation.
pub fn handle_with<S: Sender>(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    sender: impl FnOnce() -> Option<S>,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(e) => return access_failure(e),
    };
    let input = match build_input(
        &user,
        "admin:access",
        &Object::from([
            ("tenant_id".into(), Value::Null),
            ("type".into(), Value::String("conversion_retry".into())),
        ]),
        services.roles,
    ) {
        Ok(input) => input,
        Err(_) => return failure(401, "invalid_identity"),
    };
    match services.opa.evaluate(Rule::Access, &input) {
        Ok(true) => (),
        Ok(false) => return failure(403, "forbidden"),
        Err(_) => return failure(503, "policy_unavailable"),
    }
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target.contains('?') || !request.body.is_empty() {
        return failure(422, "invalid_conversion_retry");
    }
    let Some(mut sender) = sender() else {
        return failure(503, "marketing_gateway_unavailable");
    };
    let result = (|| {
        let mut conn = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut conn, "BEGIN", Transaction::InTransaction)?;
        let candidates = rows(
            &mut conn,
            include_str!("../../sql/conversion_retry.sql"),
            &[Some(&now.isoformat())],
        )?;
        command(&mut conn, "ROLLBACK", Transaction::Idle)?;
        Ok::<_, Error>(candidates)
    })();
    let candidates = match result {
        Ok(c) => c,
        Err(_) => return failure(503, "conversion_retry_unavailable"),
    };
    let mut retried = 0_u64;
    let mut delivered = 0_u64;
    let mut rejected = 0_u64;
    let mut skipped = 0_u64;
    let mut halted = Value::Null;
    'events: for row in candidates {
        let Ok(Some(id)) = text(&row, "id") else {
            return failure(503, "conversion_retry_unavailable");
        };
        let mut attempted = false;
        for (name, target) in [("funnel", Target::Funnel), ("google", Target::Google)] {
            if row.get(name) != Some(&Value::Bool(true)) {
                continue;
            }
            let outcome =
                conversion_delivery::deliver(services.database, id, target, now, &mut sender);
            match outcome {
                Ok(Outcome::Delivered) => {
                    delivered += 1;
                    attempted = true;
                }
                Ok(Outcome::Rejected) => {
                    rejected += 1;
                    attempted = true;
                }
                Ok(Outcome::Skipped | Outcome::AlreadyAttempted) => skipped += 1,
                other => {
                    if attempted
                        || matches!(other, Ok(Outcome::Unknown) | Err(Error::OutcomeUnknown))
                    {
                        retried += 1;
                    }
                    halted = Value::Object(Object::from([
                        ("id".into(), Value::String(id.into())),
                        ("target".into(), Value::String(name.into())),
                        (
                            "reason".into(),
                            Value::String(
                                if matches!(
                                    other,
                                    Ok(Outcome::Unknown) | Err(Error::OutcomeUnknown)
                                ) {
                                    "outcome_unknown"
                                } else {
                                    "delivery_unavailable"
                                }
                                .into(),
                            ),
                        ),
                    ]));
                    break 'events;
                }
            }
        }
        if attempted {
            retried += 1;
        }
    }
    no_store(Response::json(
        200,
        &Value::Object(Object::from([
            ("retried".into(), Value::from(retried)),
            ("delivered".into(), Value::from(delivered)),
            ("rejected".into(), Value::from(rejected)),
            ("skipped".into(), Value::from(skipped)),
            ("halted".into(), halted),
        ])),
    ))
}
