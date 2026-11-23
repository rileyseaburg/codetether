//! Native OIDC code-login HTTP routes. Callback credentials are returned as
//! no-store JSON for the same-origin client, never placed in a redirect URL.
use super::{
    auth_enrollment, auth_logout,
    conversation_runtime::Authenticate,
    execution_claim::Error,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    identity::{keycloak_code, keycloak_revocation},
    json::{Object, Value},
    policy::Rule,
    sessions::{
        SessionStore,
        authorization::{self, Store},
        authorization_browser as browser,
    },
};
pub const START: &str = "/v1/auth/oidc/start";
pub const CALLBACK: &str = "/v1/auth/oidc/callback";
pub struct Config {
    pub issuer: String,
    pub redirect_uri: String,
    pub provider: auth_logout::Config,
    pub limit: u32,
}
impl Config {
    fn borrowed(&self) -> authorization::Config<'_> {
        authorization::Config {
            issuer: &self.issuer,
            realm: &self.provider.realm,
            client_id: &self.provider.client_id,
            redirect_uri: &self.redirect_uri,
        }
    }
    fn origin(&self) -> Result<&str, Error> {
        let origin = self
            .redirect_uri
            .strip_suffix(CALLBACK)
            .ok_or(Error::Invalid)?;
        let host = origin.strip_prefix("https://").ok_or(Error::Invalid)?;
        if host.is_empty()
            || host.contains(['/', '?', '#', '@'])
            || host.chars().any(|c| c.is_whitespace() || c.is_control())
            || !(1..=10000).contains(&self.limit)
        {
            return Err(Error::Invalid);
        }
        Ok(origin)
    }
}
pub fn recognizes(path: &str) -> bool {
    matches!(path, START | CALLBACK)
}
pub fn from_env<A: Authenticate>(request: &Request, auth: &A, services: Services<'_>) -> Response {
    let result = (|| {
        let get = |name| std::env::var(name).map_err(|_| Error::Unavailable);
        let config = Config {
            issuer: get("KEYCLOAK_ISSUER")?,
            redirect_uri: get("CODETETHER_OIDC_REDIRECT_URI")?,
            provider: auth_logout::Config::from_env_for("CODETETHER_KEYCLOAK_TOKEN_ADDR")?,
            limit: get("CODETETHER_OIDC_REQUESTS_PER_MINUTE")?
                .parse()
                .map_err(|_| Error::Invalid)?,
        };
        let states = Store::new(super::auth_session_reads::configured_client()?);
        let sessions = super::auth_session_reads::configured_store()?;
        Ok(handle(request, auth, services, &config, &states, &sessions))
    })();
    result.unwrap_or_else(|_: Error| {
        let mut response = failure(503, "oidc_not_configured");
        if request.path() == CALLBACK {
            browser::clear_cookie(&mut response);
        }
        response
    })
}
pub fn handle<A: Authenticate>(
    request: &Request,
    auth: &A,
    services: Services<'_>,
    config: &Config,
    states: &Store,
    sessions: &SessionStore,
) -> Response {
    let result = (|| {
        if !recognizes(request.path()) {
            return Ok(failure(404, "not_found"));
        }
        if request.method != "GET" {
            return Ok(failure(405, "method_not_allowed"));
        }
        if !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let origin = config.origin()?;
        let origins = request.header_values("origin").collect::<Vec<_>>();
        if !origins.is_empty() && origins.as_slice() != [origin.as_bytes()] {
            return Err(Error::Forbidden);
        }
        let policy = Object::from([
            ("action".into(), Value::String("auth:login".into())),
            (
                "user".into(),
                Value::Object(Object::from([
                    ("user_id".into(), Value::String(String::new())),
                    ("roles".into(), Value::Array(vec![])),
                    ("auth_source".into(), Value::String("public".into())),
                ])),
            ),
            ("resource".into(), Value::Object(Object::new())),
        ]);
        let allowed = || {
            services
                .opa
                .evaluate(Rule::Access, &policy)
                .unwrap_or(false)
        };
        if !allowed() {
            return Err(Error::Forbidden);
        }
        if !super::signup_admission::admit(services.database, config.limit)? {
            let mut r = failure(429, "oidc_rate_limit_exceeded");
            r.headers.push(("Retry-After".into(), "60".into()));
            return Ok(r);
        }
        if request.path() == START {
            if request.target != START {
                return Err(Error::Invalid);
            }
            return browser::begin(states, config.borrowed()).map_err(|_| Error::Unavailable);
        }
        let callback =
            browser::consume(states, config.borrowed(), request).map_err(|_| Error::Forbidden)?;
        let challenge =
            keycloak_code::challenge(&callback.saved.verifier).map_err(|_| Error::Forbidden)?;
        let response = keycloak_code::exchange(
            &config.provider.gateway,
            keycloak_revocation::Client {
                realm: &callback.saved.realm,
                client_id: &callback.saved.client_id,
                secret: config.provider.secret.as_deref(),
            },
            keycloak_code::Transaction {
                redirect_uri: &callback.saved.redirect_uri,
                expected_challenge: &challenge,
            },
            &callback.code,
            &callback.saved.verifier,
            allowed,
        )
        .map_err(|_| Error::Unavailable)?;
        let session = auth_enrollment::enroll(
            auth,
            &response,
            &callback.saved.client_id,
            &callback.saved.nonce,
            services,
            sessions,
        )?;
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("session".into(), session.public_value()),
                (
                    "access_token".into(),
                    Value::String(session.access_token().into()),
                ),
                (
                    "refresh_token".into(),
                    session
                        .refresh_token()
                        .map(|v| Value::String(v.into()))
                        .unwrap_or(Value::Null),
                ),
            ])),
        )))
    })();
    let mut response = result.unwrap_or_else(|e| match e {
        Error::Invalid => failure(422, "invalid_oidc_request"),
        Error::Forbidden => failure(403, "oidc_login_rejected"),
        Error::Conflict => failure(409, "oidc_session_conflict"),
        _ => failure(503, "oidc_login_unavailable"),
    });
    if request.path() == CALLBACK {
        browser::clear_cookie(&mut response);
    }
    response
}
