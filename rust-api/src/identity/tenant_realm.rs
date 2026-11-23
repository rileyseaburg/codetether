//! Keycloak full-realm import. The caller owns durable admission, secrets and
//! reconciliation; this transport never retries or adopts a conflicting realm.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Rejected(u16),
    Unknown,
}
/// Caller-owned values; intentionally not Debug/Clone. Never journal plaintext
/// passwords or client secrets. Persist secret references in the orchestrator.
pub struct Input<'a> {
    pub slug: &'a str,
    pub domain: &'a str,
    pub tenant_id: &'a str,
    pub operation_id: &'a str,
    pub admin_id: &'a str,
    pub email: &'a str,
    pub password: &'a str,
    pub first_name: &'a str,
    pub last_name: &'a str,
    pub email_verified: bool,
    pub api_secret: &'a str,
    pub web_redirects: &'a [&'a str],
    pub web_origins: &'a [&'a str],
    pub mobile_redirects: &'a [&'a str],
}
pub struct Import {
    pub(super) body: String,
    pub(super) realm: String,
    pub(super) admin_id: String,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub realm: String,
    pub admin_id: String,
}
fn s(v: impl Into<String>) -> Value {
    Value::String(v.into())
}
fn obj(v: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(v.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn bounded(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
pub(crate) fn uri(v: &str, mobile: bool, origin: bool) -> bool {
    if !bounded(v, 2048) || !v.is_ascii() || v.bytes().any(|b| b <= 32 || b"*#\\".contains(&b)) {
        return false;
    }
    let Some((scheme, rest)) = v.split_once("://") else {
        return false;
    };
    let host = rest.split(['/', '?']).next().unwrap_or("");
    if host.is_empty() || host.contains('@') || host.contains('%') {
        return false;
    }
    if origin && rest != host {
        return false;
    }
    match scheme {
        "https" => true,
        "http" => {
            host == "localhost"
                || host == "127.0.0.1"
                || host == "[::1]"
                || ["localhost:", "127.0.0.1:", "[::1]:"].iter().any(|p| {
                    host.strip_prefix(p)
                        .is_some_and(|port| port.parse::<u16>().is_ok_and(|p| p > 0))
                })
        }
        "codetether" => mobile && !origin,
        _ => false,
    }
}
fn urls(values: &[&str], mobile: bool, origin: bool, required: bool) -> Result<Value, Error> {
    if (required && values.is_empty())
        || values.len() > 32
        || values.iter().any(|v| !uri(v, mobile, origin))
    {
        return Err(Error::Invalid);
    }
    Ok(Value::Array(values.iter().map(|v| s(*v)).collect()))
}
impl Import {
    pub fn new(input: Input<'_>) -> Result<Self, Error> {
        if !label(input.slug)
            || input.domain.len() > 190
            || !input.domain.contains('.')
            || !input.domain.split('.').all(label)
            || ![input.tenant_id, input.operation_id, input.admin_id]
                .iter()
                .all(|v| bounded(v, 255))
            || !bounded(input.email, 254)
            || !input.email.contains('@')
            || input.email.chars().any(char::is_whitespace)
            || !bounded(input.password, 4096)
            || input.first_name.len() > 255
            || input.last_name.len() > 255
            || input
                .first_name
                .chars()
                .chain(input.last_name.chars())
                .any(char::is_control)
            || input.api_secret.len() < 32
            || input.api_secret.len() > 256
            || !input
                .api_secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(Error::Invalid);
        }
        let realm = format!("{}.{}", input.slug, input.domain);
        let web_redirects = urls(input.web_redirects, false, false, true)?;
        let web_origins = urls(input.web_origins, false, true, false)?;
        let mobile_redirects = urls(input.mobile_redirects, true, false, true)?;
        let client = |kind: &str, public: bool, redirects: Value, origins: Value| {
            let mut o = Object::from([
                ("clientId".into(), s(format!("{}-{kind}", input.slug))),
                ("name".into(), s(format!("{} - {kind}", input.slug))),
                ("protocol".into(), s("openid-connect")),
                ("enabled".into(), Value::Bool(true)),
                ("publicClient".into(), Value::Bool(public)),
                ("standardFlowEnabled".into(), Value::Bool(public)),
                ("directAccessGrantsEnabled".into(), Value::Bool(false)),
                ("implicitFlowEnabled".into(), Value::Bool(false)),
                ("serviceAccountsEnabled".into(), Value::Bool(!public)),
                ("authorizationServicesEnabled".into(), Value::Bool(false)),
                ("redirectUris".into(), redirects),
                ("webOrigins".into(), origins),
            ]);
            o.insert(
                "protocolMappers".into(),
                Value::Array(vec![obj([
                    ("name", s("codetether-api-audience")),
                    ("protocol", s("openid-connect")),
                    ("protocolMapper", s("oidc-audience-mapper")),
                    (
                        "config",
                        obj([
                            ("included.client.audience", s(format!("{}-api", input.slug))),
                            ("id.token.claim", s("false")),
                            ("access.token.claim", s("true")),
                        ]),
                    ),
                ])]),
            );
            if public {
                o.insert(
                    "attributes".into(),
                    obj([("pkce.code.challenge.method", s("S256"))]),
                );
            } else {
                o.insert("secret".into(), s(input.api_secret));
                o.insert("clientAuthenticatorType".into(), s("client-secret"));
            }
            Value::Object(o)
        };
        let clients = vec![
            client("spa", true, web_redirects, web_origins),
            client("api", false, Value::Array(vec![]), Value::Array(vec![])),
            client("mobile", true, mobile_redirects, Value::Array(vec![])),
        ];
        let user = obj([
            ("id", s(input.admin_id)),
            ("username", s(input.email)),
            ("email", s(input.email)),
            ("firstName", s(input.first_name)),
            ("lastName", s(input.last_name)),
            ("enabled", Value::Bool(true)),
            ("emailVerified", Value::Bool(input.email_verified)),
            (
                "credentials",
                Value::Array(vec![obj([
                    ("type", s("password")),
                    ("value", s(input.password)),
                    ("temporary", Value::Bool(false)),
                ])]),
            ),
            ("realmRoles", Value::Array(vec![s("admin")])),
        ]);
        let mut body = Object::from([
            ("realm".into(), s(&realm)),
            (
                "displayName".into(),
                s(format!("{} - CodeTether", input.slug)),
            ),
            ("sslRequired".into(), s("external")),
            (
                "attributes".into(),
                obj([
                    ("codetether.tenant_id", s(input.tenant_id)),
                    ("codetether.operation_id", s(input.operation_id)),
                ]),
            ),
            ("clients".into(), Value::Array(clients)),
            ("users".into(), Value::Array(vec![user])),
            (
                "roles".into(),
                obj([(
                    "realm",
                    Value::Array(vec![obj([
                        ("name", s("admin")),
                        ("description", s("Administrator role")),
                        ("composite", Value::Bool(false)),
                        ("clientRole", Value::Bool(false)),
                    ])]),
                )]),
            ),
        ]);
        for (k, v) in [
            ("enabled", true),
            ("registrationAllowed", false),
            ("registrationEmailAsUsername", true),
            ("rememberMe", true),
            ("verifyEmail", true),
            ("loginWithEmailAllowed", true),
            ("duplicateEmailsAllowed", false),
            ("resetPasswordAllowed", true),
            ("editUsernameAllowed", false),
            ("bruteForceProtected", true),
            ("permanentLockout", false),
        ] {
            body.insert(k.into(), Value::Bool(v));
        }
        for (k, v) in [
            ("maxFailureWaitSeconds", 900_u64),
            ("minimumQuickLoginWaitSeconds", 60),
            ("waitIncrementSeconds", 60),
            ("quickLoginCheckMilliSeconds", 1000),
            ("maxDeltaTimeSeconds", 43200),
            ("failureFactor", 30),
            ("accessTokenLifespan", 300),
            ("ssoSessionIdleTimeout", 1800),
            ("ssoSessionMaxLifespan", 36000),
            ("offlineSessionIdleTimeout", 2592000),
            ("accessCodeLifespan", 60),
            ("accessCodeLifespanUserAction", 300),
            ("accessCodeLifespanLogin", 1800),
        ] {
            body.insert(k.into(), v.into());
        }
        Ok(Self {
            body: json::encode(&Value::Object(body)),
            realm,
            admin_id: input.admin_id.into(),
        })
    }
    /// Non-secret configuration for durable intent comparison. Secret versions
    /// must be supplied separately by the trusted secret-store adapter.
    pub(crate) fn manifest(&self) -> Result<Object, Error> {
        let Value::Object(mut manifest) = json::parse(&self.body).map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        let Some(Value::Array(clients)) = manifest.remove("clients") else {
            return Err(Error::Invalid);
        };
        let mut public_clients = Vec::new();
        for client in clients {
            let Value::Object(mut client) = client else {
                return Err(Error::Invalid);
            };
            client.remove("secret");
            public_clients.push(Value::Object(client));
        }
        manifest.insert("clients".into(), Value::Array(public_clients));
        let Some(Value::Array(users)) = manifest.remove("users") else {
            return Err(Error::Invalid);
        };
        let mut public_users = Vec::new();
        for user in users {
            let Value::Object(mut user) = user else {
                return Err(Error::Invalid);
            };
            user.remove("credentials");
            public_users.push(Value::Object(user));
        }
        manifest.insert("users".into(), Value::Array(public_users));
        Ok(manifest)
    }
    pub fn realm(&self) -> &str {
        &self.realm
    }
    /// One send only per call; a durable caller must prevent duplicate calls.
    /// 409 is a conflict, never evidence that this attempt owns the realm.
    pub fn send(
        &self,
        client: &LocalClient,
        authorize: impl FnOnce() -> bool,
    ) -> Result<Receipt, Error> {
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = client
            .post_json("/admin/realms", self.body.as_bytes())
            .map_err(|_| Error::Unknown)?;
        match response.status {
            201 => Ok(Receipt {
                realm: self.realm.clone(),
                admin_id: self.admin_id.clone(),
            }),
            409 => Err(Error::Conflict),
            400 | 401 | 403 => Err(Error::Rejected(response.status)),
            _ => Err(Error::Unknown),
        }
    }
}
