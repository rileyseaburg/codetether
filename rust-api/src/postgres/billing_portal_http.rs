//! HTTP adapter for self-service billing portal and checkout sessions.
use super::{
    billing_checkout, billing_portal,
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
pub const CHECKOUT_PATH: &str = "/v1/users/billing/checkout";
#[derive(Clone)]
pub struct Config {
    client: LocalClient,
    origins: Vec<String>,
    portal_enabled: bool,
    checkout_enabled: bool,
    tenant_portal_enabled: bool,
    tenant_checkout_enabled: bool,
}
impl Config {
    pub fn new(client: LocalClient, origins: Vec<String>) -> Result<Self, Error> {
        if origins.is_empty()
            || origins.len() > 64
            || origins.iter().any(|o| !billing_portal::allowed(o, &[o]))
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            client,
            origins,
            portal_enabled: true,
            checkout_enabled: false,
            tenant_portal_enabled: false,
            tenant_checkout_enabled: false,
        })
    }
    pub fn with_tenant_checkout(mut self, enabled: bool) -> Self {
        self.tenant_checkout_enabled = enabled;
        self
    }
    pub fn with_tenant_portal(mut self, enabled: bool) -> Self {
        self.tenant_portal_enabled = enabled;
        self
    }
    pub fn with_routes(mut self, portal: bool, checkout: bool) -> Self {
        self.portal_enabled = portal;
        self.checkout_enabled = checkout;
        self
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
    let checkout = request.path() == CHECKOUT_PATH;
    let tenant_checkout = request.path() == super::tenant_checkout::PATH;
    let tenant_portal = request.path() == super::tenant_portal::PATH;
    let path = if tenant_checkout {
        super::tenant_checkout::PATH
    } else if checkout {
        CHECKOUT_PATH
    } else if tenant_portal {
        super::tenant_portal::PATH
    } else {
        PATH
    };
    if request.target != path || request.body.len() > 16384 {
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
    if (tenant_checkout && !config.tenant_checkout_enabled)
        || (checkout && !config.checkout_enabled)
        || (tenant_portal && !config.tenant_portal_enabled)
        || (!checkout && !tenant_checkout && !tenant_portal && !config.portal_enabled)
    {
        return failure(503, "billing_route_not_configured");
    }
    let fields = if tenant_checkout {
        &["plan", "success_url", "cancel_url"][..]
    } else if checkout {
        &["tier", "success_url", "cancel_url"][..]
    } else {
        &["return_url"][..]
    };
    if body.len() != fields.len()
        || fields
            .iter()
            .any(|name| !matches!(body.get(*name), Some(Value::String(_))))
    {
        return failure(422, "invalid_billing_request");
    }
    let value = |name: &str| match body.get(name) {
        Some(Value::String(s)) => s.as_str(),
        _ => unreachable!(),
    };
    if checkout && !matches!(value("tier"), "pro" | "agency") {
        return failure(400, "invalid_tier");
    }
    if tenant_checkout && super::tenant_checkout::price(value("plan")).is_none() {
        return failure(400, "invalid_plan");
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
    let result = if tenant_checkout {
        super::tenant_checkout::create(
            &services,
            identity,
            super::tenant_checkout::Request {
                operation: &key,
                plan: value("plan"),
                success_url: value("success_url"),
                cancel_url: value("cancel_url"),
                allowed_origins: &origins,
            },
            now,
            &config.client,
        )
    } else if tenant_portal {
        super::tenant_portal::create(
            &services,
            identity,
            billing_portal::Request {
                operation: &key,
                return_url: value("return_url"),
                allowed_origins: &origins,
            },
            now,
            &config.client,
        )
    } else if checkout {
        billing_checkout::create(
            &services,
            identity,
            billing_checkout::Request {
                operation: &key,
                tier: value("tier"),
                success_url: value("success_url"),
                cancel_url: value("cancel_url"),
                allowed_origins: &origins,
            },
            now,
            &config.client,
        )
    } else {
        billing_portal::create(
            &services,
            identity,
            billing_portal::Request {
                operation: &key,
                return_url: value("return_url"),
                allowed_origins: &origins,
            },
            now,
            &config.client,
        )
    };
    let mut response = match result {
        Ok(session) => Response::json(
            200,
            &Value::Object(crate::json::Object::from([(
                (if checkout || tenant_checkout {
                    "checkout_url"
                } else {
                    "portal_url"
                })
                .into(),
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
