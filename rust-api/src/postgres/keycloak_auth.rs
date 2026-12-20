//! Request authentication for Keycloak users. Tenant scope is looked up from
//! the verified realm on each request, never copied from token or HTTP fields.
use super::{Transaction, conversation_runtime::Authenticate, usage::Config};
use crate::{
    conversations::worker_sync,
    http::Request,
    identity::keycloak_verify::{self, TrustedIssuer},
    json::{Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
};

pub struct KeycloakAuthentication {
    issuer: TrustedIssuer,
    pub(super) database: Config,
}
/// Request-scoped user context; no public constructor and no bearer credential.
pub struct AuthenticatedUser {
    context: Object,
    database: Config,
    token_digest: String,
    expires_at: u64,
}
impl IdentityVerifier for AuthenticatedUser {
    fn verify(&self) -> Result<Object, AccessError> {
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_|AccessError::Unavailable)?.as_secs();
        if now>=self.expires_at{return Err(AccessError::Unauthenticated)}
        super::keycloak_revocations::check(&self.database,&self.token_digest)?;
        Ok(self.context.clone())
    }
}
impl worker_sync::IdentityVerifier for AuthenticatedUser {
    fn verify_worker(&self) -> Result<worker_sync::WorkerIdentity, worker_sync::Error> {
        Err(worker_sync::Error::Forbidden)
    }
    fn verify_worker_stream(&self) -> Result<worker_sync::StreamIdentity, worker_sync::Error> {
        Err(worker_sync::Error::Forbidden)
    }
}
impl KeycloakAuthentication {
    pub fn new(issuer: TrustedIssuer, database: Config) -> Self {
        Self { issuer, database }
    }
    fn tenant(&self, realm: &str) -> Result<Value, AccessError> {
        let mut connection = self
            .database
            .connect()
            .map_err(|_| AccessError::Unavailable)?;
        let result = connection
            .query(
                "SELECT id FROM tenants WHERE realm_name=$1 LIMIT 2",
                &[Some(realm)],
            )
            .map_err(|_| AccessError::Unavailable)?;
        if result.transaction != Transaction::Idle
            || result.columns != ["id"]
            || result.rows.len() > 1
            || !result.command.starts_with("SELECT ")
        {
            return Err(AccessError::Unavailable);
        }
        match result.rows.as_slice() {
            [] => Ok(Value::Null),
            [row] => match row.as_slice() {
                [Some(id)]
                    if !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control) =>
                {
                    Ok(Value::String(id.clone()))
                }
                _ => Err(AccessError::Unavailable),
            },
            _ => Err(AccessError::Unavailable),
        }
    }
}
impl Authenticate for KeycloakAuthentication {
    type Identity = AuthenticatedUser;
    fn authentication_status(&self) -> Object {
        let (issuer, realm) = self.issuer.configuration();
        let suffix = format!("/realms/{realm}");
        Object::from([
            ("available".into(), Value::Bool(true)),
            ("message".into(), Value::String("Keycloak authentication configured".into())),
            ("keycloak_url".into(), Value::String(issuer.strip_suffix(&suffix).unwrap_or(issuer).into())),
            ("realm".into(), Value::String(realm.into())),
        ])
    }

    fn authenticate_login(&self, response: &crate::identity::keycloak_code::Response, client: &str, nonce: &str) -> Result<Self::Identity, AccessError> {
        KeycloakAuthentication::authenticate_login(self, response, client, nonce)
    }
    fn authenticate(&self, request: &Request) -> Result<Self::Identity, AccessError> {
        let compact = bearer(request)?;
        self.authenticate_token(compact)
    }
}
impl KeycloakAuthentication {
    /// Bind the ID token and access credential from one code exchange. The
    /// client and nonce must come from the consumed authorization transaction.
    pub fn authenticate_login(
        &self,
        response: &crate::identity::keycloak_code::Response,
        client_id: &str,
        nonce: &str,
    ) -> Result<AuthenticatedUser, AccessError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| AccessError::Unavailable)?.as_secs();
        let access = response.tokens().access_token().map_err(|_| AccessError::Unauthenticated)?;
        let id = self.issuer.verify_id(
            response.id_token().map_err(|_| AccessError::Unauthenticated)?,
            i64::try_from(now).map_err(|_| AccessError::Unavailable)?,
            client_id, nonce, access,
        ).map_err(|_| AccessError::Unauthenticated)?;
        let user = self.authenticate_token(access)?;
        if user.context.get("user_id") != Some(&Value::String(id.subject().into())) {
            return Err(AccessError::Unauthenticated);
        }
        Ok(user)
    }
    /// Verify a compact credential with the current clock and tenant mapping.
    /// Background callers must call again for every authorization check.
    pub fn authenticate_token(&self, compact: &str) -> Result<AuthenticatedUser, AccessError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| AccessError::Unavailable)?
            .as_secs();
        let now = i64::try_from(now).map_err(|_| AccessError::Unavailable)?;
        let token = self.issuer.verify(compact, now).map_err(|e| {
            eprintln!("auth_reject: keycloak_verify={e:?}");
            match e {
                keycloak_verify::Error::KeysExpired
                | keycloak_verify::Error::KeysUnavailable
                | keycloak_verify::Error::Configuration => AccessError::Unavailable,
                _ => AccessError::Unauthenticated,
            }
        })?;
        let claims = token.claims();
        let roles = match claims.get("realm_access") {
            None | Some(Value::Null) => Value::Array(vec![]),
            Some(Value::Object(realm)) => match string_list(realm.get("roles")) {
                Ok(roles) => roles,
                Err(error) => {
                    eprintln!("auth_reject: keycloak_claim=realm_access_roles");
                    return Err(error);
                }
            },
            _ => {
                eprintln!("auth_reject: keycloak_claim=realm_access");
                return Err(AccessError::Unauthenticated);
            }
        };
        let scope = optional_text(claims, "scope", 32768)?;
        let scopes: Vec<_> = scope
            .split_ascii_whitespace()
            .map(|s| Value::String(s.into()))
            .collect();
        let scopes = string_list(Some(&Value::Array(scopes))).map_err(|error| {
            eprintln!("auth_reject: keycloak_claim=scope");
            error
        })?;
        let mut context = Object::from([
            ("user_id".into(), Value::String(token.subject().into())),
            ("realm_name".into(), Value::String(token.realm().into())),
            ("auth_source".into(), Value::String("keycloak".into())),
            ("roles".into(), roles),
            ("scopes".into(), scopes),
        ]);
        for (target, source) in [
            ("email", "email"),
            ("username", "preferred_username"),
            ("name", "name"),
        ] {
            context.insert(
                target.into(),
                Value::String(optional_text(claims, source, 4096)?.into()),
            );
        }
        context.insert("email_verified".into(), Value::Bool(claims.get("email_verified") == Some(&Value::Bool(true))));
        context.insert("tenant_id".into(), self.tenant(token.realm())?);
        let Some(Value::Number(expires))=claims.get("exp")else{
            eprintln!("auth_reject: keycloak_claim=exp");
            return Err(AccessError::Unauthenticated)
        };
        let expires_at=expires.as_str().parse::<u64>().map_err(|_|{
            eprintln!("auth_reject: keycloak_claim=exp");
            AccessError::Unauthenticated
        })?;
        let user=AuthenticatedUser { context,database:self.database.clone(),token_digest:super::keycloak_revocations::digest(compact),expires_at };
        user.verify().map_err(|error| {
            eprintln!("auth_reject: keycloak_claim=user_verify");
            error
        })?;
        Ok(user)
    }
}
fn optional_text<'a>(claims: &'a Object, key: &str, limit: usize) -> Result<&'a str, AccessError> {
    match claims.get(key) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) if s.len() <= limit && !s.chars().any(char::is_control) => Ok(s),
        _ => {
            eprintln!("auth_reject: keycloak_claim=optional_text source={key}");
            Err(AccessError::Unauthenticated)
        },
    }
}
fn string_list(value: Option<&Value>) -> Result<Value, AccessError> {
    match value {
        None | Some(Value::Null)=>Ok(Value::Array(vec![])),
        Some(Value::Array(values)) if values.len()<=128 && values.iter().all(|v|matches!(v,Value::String(s) if !s.is_empty() && s.len()<=256 && !s.chars().any(char::is_control)))=>Ok(Value::Array(values.clone())),
        _=>Err(AccessError::Unauthenticated),
    }
}
pub(super) fn bearer(request: &Request) -> Result<&str, AccessError> {
    let mut headers = request.header_values("authorization");
    let value = headers.next().ok_or(AccessError::Unauthenticated)?;
    if headers.next().is_some() {
        return Err(AccessError::Unauthenticated);
    }
    let value = std::str::from_utf8(value).map_err(|_| AccessError::Unauthenticated)?;
    let (scheme, token) = value.split_once(' ').ok_or(AccessError::Unauthenticated)?;
    let token = token.trim_start_matches(' ');
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.len() > 65536
        || token.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(AccessError::Unauthenticated);
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Header;
    #[test]
    fn bearer_credentials_require_one_unambiguous_authorization_header() {
        let mut request = Request {
            method: "GET".into(),
            target: "/v1/tenants/me?access_token=ignored".into(),
            headers: vec![Header {
                name: "cookie".into(),
                value: b"access_token=ignored".to_vec(),
            }],
            trailers: vec![],
            body: vec![],
        };
        assert!(bearer(&request).is_err());
        for value in [
            b"Basic abc".as_slice(),
            b"Bearer",
            b"Bearer ",
            b"Bearer a b",
            b"Bearer\tabc",
            b"Bearer abc ",
            b"Bearer abc\n",
        ] {
            request.headers = vec![Header {
                name: "authorization".into(),
                value: value.to_vec(),
            }];
            assert!(bearer(&request).is_err());
        }
        request.headers = vec![Header {
            name: "Authorization".into(),
            value: b"bEaReR  compact.jwt.value".to_vec(),
        }];
        assert_eq!(bearer(&request).unwrap(), "compact.jwt.value");
        request.headers.push(request.headers[0].clone());
        assert!(bearer(&request).is_err());
    }
}