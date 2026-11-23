//! HTTP adapter for self-service billing portal sessions.
use super::{
    billing_portal,
    execution_claim::Error,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    ids::Uuid,
    json::{self, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
pub const PATH: &str = "/v1/users/billing/portal";
#[derive(Clone)]
pub struct Config {
    client: LocalClient,
    origins: Vec<String>,
}
impl Config {
    pub fn new(client: LocalClient, origins: Vec<String>) -> Result<Self, Error> {
        if origins.is_empty()
            || origins.len() > 64
            || origins.iter().any(|o| !billing_portal::allowed(o, &[o]))
        {
            return Err(Error::Invalid);
        }
        Ok(Self { client, origins })
    }
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    now: &Timestamp,
    config: Option<&Config>,
) -> Response {
    if request.method != "POST" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "POST".into()));
        return r;
    }
    if request.target != PATH || request.body.len() > 8192 {
        return failure(422, "invalid_portal_request");
    }
    let Some(config) = config else {
        return failure(503, "billing_portal_not_configured");
    };
    let Some(Value::Object(body)) = std::str::from_utf8(&request.body)
        .ok()
        .and_then(|s| json::parse(s).ok())
    else {
        return failure(422, "invalid_portal_request");
    };
    let Some(Value::String(url)) = body.get("return_url") else {
        return failure(422, "return_url_required");
    };
    if body.len() != 1 {
        return failure(422, "invalid_portal_request");
    }
    let keys = request.header_values("idempotency-key").collect::<Vec<_>>();
    let key = match keys.as_slice() {
        [] => match Uuid::generate() {
            Ok(id) => id.hyphenated(),
            Err(_) => return failure(503, "operation_id_unavailable"),
        },
        [key] => match std::str::from_utf8(key) {
            Ok(s)
                if !s.is_empty()
                    && s.len() <= 255
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) =>
            {
                s.into()
            }
            _ => return failure(422, "invalid_idempotency_key"),
        },
        _ => return failure(422, "invalid_idempotency_key"),
    };
    let origins = config
        .origins
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let result = billing_portal::create(
        &services,
        identity,
        billing_portal::Request {
            operation: &key,
            return_url: url,
            allowed_origins: &origins,
        },
        now,
        &config.client,
    );
    let mut response = match result {
        Ok(session) => Response::json(
            200,
            &Value::Object(crate::json::Object::from([(
                "portal_url".into(),
                Value::String(session.url),
            )])),
        ),
        Err(Error::Invalid) => failure(422, "invalid_portal_request"),
        Err(Error::Forbidden) => failure(403, "billing_forbidden"),
        Err(Error::Conflict) => failure(409, "billing_operation_conflict"),
        Err(Error::OutcomeUnknown) => failure(503, "billing_outcome_unknown"),
        Err(Error::Unavailable) => failure(503, "billing_unavailable"),
    };
    response.headers.push(("Idempotency-Key".into(), key));
    no_store(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_requires_explicit_origins() {
        let client = || {
            LocalClient::new(
                "127.0.0.1:9010".parse().unwrap(),
                std::time::Duration::from_secs(1),
            )
            .unwrap()
        };
        for origins in [
            vec![],
            vec!["".into()],
            vec!["https://app.example/path".into()],
            vec!["https://user@app.example".into()],
            vec!["https://app.example/".into()],
        ] {
            assert!(Config::new(client(), origins).is_err());
        }
        assert!(
            Config::new(
                client(),
                vec![
                    "https://app.example".into(),
                    "https://192.168.50.101:3004".into()
                ]
            )
            .is_ok()
        );
    }
}
