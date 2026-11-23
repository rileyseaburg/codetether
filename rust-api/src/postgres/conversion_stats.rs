//! Global conversion analytics for platform administrators.
use super::{
    Transaction,
    execution_claim::{Error, command, one},
    execution_rest::{access_failure, failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
};
pub const PATH: &str = "/v1/proactive/conversions/stats";
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &crate::timestamp::Timestamp,
) -> Response {
    let user = match identity.verify() {
        Ok(user) => user,
        Err(error) => return access_failure(error),
    };
    let input = match build_input(
        &user,
        "admin:access",
        &Object::from([
            ("tenant_id".into(), Value::Null),
            ("type".into(), Value::String("conversion_stats".into())),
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
    if request.method != "GET" {
        let mut response = failure(405, "method_not_allowed");
        response.headers.push(("Allow".into(), "GET".into()));
        return response;
    }
    let Some(days) = period(request) else {
        return failure(422, "invalid_conversion_period");
    };
    let result = (|| {
        let config = services.database;
        let mut connection = config.connect().map_err(|_| Error::Unavailable)?;
        command(&mut connection, "BEGIN", Transaction::InTransaction)?;
        let data = one(
            &mut connection,
            include_str!("../../sql/conversion_stats.sql"),
            &[Some(&days.to_string()), Some(&now.isoformat())],
        )?
        .ok_or(Error::Unavailable)?;
        command(&mut connection, "ROLLBACK", Transaction::Idle)?;
        if data.get("too_large") == Some(&Value::Bool(true)) {
            return Ok(Value::Null);
        }
        Ok::<_, Error>(Value::Object(Object::from([
            ("stats".into(), Value::Object(data)),
            ("enabled".into(), Value::Bool(false)),
            ("running".into(), Value::Bool(false)),
            ("stats_available".into(), Value::Bool(true)),
        ])))
    })();
    match result {
        Ok(Value::Null) => failure(413, "conversion_stats_too_large"),
        Ok(data) if json::encode(&data).len() <= 1024 * 1024 => {
            no_store(Response::json(200, &data))
        }
        Ok(_) => failure(413, "conversion_stats_too_large"),
        Err(_) => failure(503, "conversion_stats_unavailable"),
    }
}

fn period(request: &Request) -> Option<u32> {
    if !request.body.is_empty() {
        return None;
    }
    let Some((_, query)) = request.target.split_once('?') else {
        return Some(30);
    };
    let mut days = None;
    for part in query.split('&') {
        let (key, value) = part.split_once('=')?;
        let decode = crate::conversations::session_listing_http::decode;
        if decode(key)? != "days" || days.is_some() {
            return None;
        }
        let value = decode(value)?.parse::<u32>().ok()?;
        if !(1..=365).contains(&value) {
            return None;
        }
        days = Some(value);
    }
    days
}
