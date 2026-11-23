//! RFC 9728 resource discovery for the configured Keycloak authorization server.
use crate::{
    http::{Request, Response},
    json::{Object, Value},
};
pub const ROOT: &str = "/.well-known/oauth-protected-resource";
pub const MCP: &str = "/.well-known/oauth-protected-resource/mcp";
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigurationError;
pub struct Config {
    origin: String,
    issuer: String,
}
impl Config {
    pub fn new(origin: String, issuer: String) -> Result<Self, ConfigurationError> {
        if !valid(&origin, true) || !valid(&issuer, false) {
            return Err(ConfigurationError);
        }
        Ok(Self { origin, issuer })
    }
    pub fn from_env() -> Result<Self, ConfigurationError> {
        Self::new(
            std::env::var("MCP_SERVER_URL").map_err(|_| ConfigurationError)?,
            std::env::var("KEYCLOAK_ISSUER").map_err(|_| ConfigurationError)?,
        )
    }
    /// Extra claims checks only; callers must verify the signature and standard
    /// claims first. `azp` is not a substitute for a resource audience.
    pub fn accepts_claims(&self, claims: &Object) -> bool {
        if claims.get("iss") != Some(&Value::String(self.issuer.clone())) {
            return false;
        }
        let resource = format!("{}/mcp", self.origin);
        match claims.get("aud") {
            Some(Value::String(audience)) => audience == &resource,
            Some(Value::Array(audiences)) => {
                !audiences.is_empty()
                    && audiences.len() <= 64
                    && audiences.iter().all(|v| matches!(v, Value::String(_)))
                    && audiences.contains(&Value::String(resource))
            }
            _ => false,
        }
    }
    pub fn respond(&self, request: &Request) -> Response {
        if request.method != "GET" {
            return error(405, "method_not_allowed");
        }
        if request.target != request.path() || !request.body.is_empty() {
            return error(422, "invalid_resource_metadata_request");
        }
        let resource = match request.path() {
            ROOT => self.origin.clone(),
            MCP => format!("{}/mcp", self.origin),
            _ => return error(404, "resource_metadata_not_found"),
        };
        let mut response = Response::json(
            200,
            &Value::Object(Object::from([
                ("resource".into(), Value::String(resource)),
                (
                    "authorization_servers".into(),
                    Value::Array(vec![Value::String(self.issuer.clone())]),
                ),
                (
                    "bearer_methods_supported".into(),
                    Value::Array(vec![Value::String("header".into())]),
                ),
                (
                    "scopes_supported".into(),
                    Value::Array(vec![
                        Value::String("mcp:read".into()),
                        Value::String("mcp:write".into()),
                    ]),
                ),
            ])),
        );
        response
            .headers
            .push(("Cache-Control".into(), "no-store".into()));
        response
    }
    /// The application no longer acts as an authorization server. Do not
    /// redirect credential-bearing requests or echo old request parameters.
    pub fn retired_issuer_response(&self) -> Response {
        let mut response = Response::json(410, &Value::Object(Object::from([
            ("error".into(), Value::String("authorization_server_retired".into())),
            ("error_description".into(), Value::String("Use the authorization server advertised by protected resource metadata. Configure the client with that provider.".into())),
            ("authorization_server".into(), Value::String(self.issuer.clone())),
            ("resource_metadata".into(), Value::String(format!("{}{MCP}", self.origin))),
        ])));
        response
            .headers
            .push(("Cache-Control".into(), "no-store".into()));
        response
    }
    pub fn challenge(&self, response: &mut Response) {
        if response.status == 401 {
            response
                .headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case("www-authenticate"));
            response.headers.push((
                "WWW-Authenticate".into(),
                format!("Bearer resource_metadata=\"{}{MCP}\"", self.origin),
            ));
        }
    }
}
fn valid(url: &str, origin: bool) -> bool {
    url.starts_with("https://")
        && !url.contains(['?', '"', '<', '>', '`'])
        && crate::identity::tenant_realm::uri(url, false, origin)
}
pub fn recognizes(path: &str) -> bool {
    path == ROOT || path.starts_with(&format!("{ROOT}/"))
}
pub fn from_env(request: &Request) -> Response {
    match Config::from_env() {
        Ok(config) => config.respond(request),
        Err(_) => error(503, "resource_metadata_not_configured"),
    }
}
pub fn challenge_from_env(response: &mut Response) {
    if let Ok(config) = Config::from_env() {
        config.challenge(response);
    }
}
fn error(status: u16, detail: &str) -> Response {
    let mut response = Response::json(
        status,
        &Value::Object(Object::from([(
            "detail".into(),
            Value::String(detail.into()),
        )])),
    );
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
}

/// Only the former Python issuer's routes, not unrelated application endpoints.
pub fn legacy_issuer(path: &str) -> bool {
    matches!(
        path,
        "/oauth/authorize"
            | "/oauth/token"
            | "/oauth/register"
            | "/oauth/revoke"
            | "/.well-known/openid-configuration"
            | "/.well-known/oauth-authorization-server"
    ) || path.starts_with("/.well-known/oauth-authorization-server/")
}
pub fn retired_issuer_from_env() -> Response {
    match Config::from_env() {
        Ok(config) => config.retired_issuer_response(),
        Err(_) => error(503, "resource_metadata_not_configured"),
    }
}
