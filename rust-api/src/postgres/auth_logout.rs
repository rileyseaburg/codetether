//! Owner-scoped login-session logout. Partial failures retain the Redis snapshot.
use super::{
    Transaction,
    execution_claim::{Error, command, one, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    identity::keycloak_revocation::{self, TokenType},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    sessions::SessionStore,
    timestamp::Timestamp,
};
use std::{io::Read, time::Duration};
pub struct Config {
    pub gateway: LocalClient,
    pub realm: String,
    pub client_id: String,
    pub secret: Option<String>,
}
impl Config {
    pub fn from_env() -> Result<Self, Error> {
        Self::from_env_for("CODETETHER_KEYCLOAK_LOGOUT_ADDR")
    }
    pub(super) fn from_env_for(address_var: &str) -> Result<Self, Error> {
        let get = |name| std::env::var(name).map_err(|_| Error::Unavailable);
        let addr: std::net::SocketAddr =
            get(address_var)?.parse().map_err(|_| Error::Unavailable)?;
        if addr.port() == 0 {
            return Err(Error::Unavailable);
        }
        let realm = get("KEYCLOAK_REALM")?;
        let client_id = get("KEYCLOAK_CLIENT_ID")?;
        if !crate::keycloak_admin::valid_realm(&realm)
            || client_id.is_empty()
            || client_id.len() > 1024
            || client_id.chars().any(char::is_control)
        {
            return Err(Error::Unavailable);
        }
        let secret = match std::env::var("CODETETHER_KEYCLOAK_SECRET_FILE") {
            Ok(path) => {
                if !std::path::Path::new(&path).is_absolute() {
                    return Err(Error::Unavailable);
                }
                let file = std::fs::File::open(path).map_err(|_| Error::Unavailable)?;
                if !file.metadata().map_err(|_| Error::Unavailable)?.is_file() {
                    return Err(Error::Unavailable);
                }
                let mut secret = String::new();
                file.take(4098)
                    .read_to_string(&mut secret)
                    .map_err(|_| Error::Unavailable)?;
                let secret = secret.strip_suffix('\n').unwrap_or(&secret);
                if secret.is_empty() || secret.len() > 4096 || secret.chars().any(char::is_control)
                {
                    return Err(Error::Unavailable);
                }
                Some(secret.into())
            }
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err(Error::Unavailable),
        };
        Ok(Self {
            gateway: LocalClient::new(addr, Duration::from_secs(5))
                .map_err(|_| Error::Unavailable)?,
            realm,
            client_id,
            secret,
        })
    }
}
pub fn recognizes(path: &str) -> bool {
    path == "/v1/auth/logout"
        || path
            .strip_prefix("/v1/auth/sessions/")
            .is_some_and(|s| !s.is_empty() && !s.contains('/'))
}
fn subject(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(&user, "sessions:delete", &Object::new(), services.roles)
        .map_err(|_| Error::Forbidden)?;
    let Some(Value::Object(who)) = input.get("user") else {
        return Err(Error::Forbidden);
    };
    let id = text(who, "user_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let tenant = text(who, "tenant_id")?
        .filter(|s| !s.is_empty())
        .ok_or(Error::Forbidden)?;
    let resource = Object::from([
        ("type".into(), Value::String("user_login_session".into())),
        ("owner_id".into(), Value::String(id.into())),
        ("tenant_id".into(), Value::String(tenant.into())),
    ]);
    let input = build_input(&user, "sessions:delete", &resource, services.roles)
        .map_err(|_| Error::Forbidden)?;
    if !services
        .opa
        .evaluate(Rule::Access, &input)
        .map_err(|_| Error::Unavailable)?
    {
        return Err(Error::Forbidden);
    }
    Ok((id.into(), tenant.into()))
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    store: &SessionStore,
    config: &Config,
    now: &Timestamp,
) -> Response {
    let result = (|| {
        let owner = subject(identity, &services)?;
        let id = if request.path() == "/v1/auth/logout" {
            if request.method != "POST" {
                return Ok(failure(405, "method_not_allowed"));
            }
            if request.target != request.path() || request.body.len() > 4096 {
                return Err(Error::Invalid);
            }
            let types = request.header_values("content-type").collect::<Vec<_>>();
            if types.len() != 1
                || !std::str::from_utf8(types[0]).is_ok_and(|s| {
                    s.split(';')
                        .next()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
                })
            {
                return Err(Error::Invalid);
            }
            let Value::Object(body) =
                json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
                    .map_err(|_| Error::Invalid)?
            else {
                return Err(Error::Invalid);
            };
            if body.len() != 1 {
                return Err(Error::Invalid);
            }
            text(&body, "session_id")?.ok_or(Error::Invalid)?.to_owned()
        } else {
            if request.method != "DELETE" {
                return Ok(failure(405, "method_not_allowed"));
            }
            if !request.body.is_empty() || request.target != request.path() {
                return Err(Error::Invalid);
            }
            crate::conversations::session_listing_http::decode(
                request
                    .path()
                    .strip_prefix("/v1/auth/sessions/")
                    .ok_or(Error::Invalid)?,
            )
            .ok_or(Error::Invalid)?
        };
        if id.is_empty() || id.len() > 512 || id.contains('/') || id.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'")
            .map_err(|_| Error::Unavailable)?;
        if one(&mut c,"SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 AND status='active' FOR SHARE",&[Some(&owner.0),Some(&owner.1)])?.is_none(){return Ok(failure(404,"user_not_found"))}
        let Some(ticket) = store
            .begin_revocation(&id, &owner.0, &owner.1, now)
            .map_err(|_| Error::Unavailable)?
        else {
            return Ok(failure(404, "session_not_found"));
        };
        let Value::Object(metadata) = ticket.session().public_value() else {
            return Err(Error::Unavailable);
        };
        if text(&metadata, "realm_name")? != Some(&config.realm) {
            return Ok(failure(409, "session_realm_mismatch"));
        }
        let access = ticket.session().access_token();
        // This is the authorization boundary: revoking this very token can make
        // later identity verification fail by design. Continue only this snapshot.
        super::keycloak_revocations::revoke(services.database, access, || {
            subject(identity, &services).is_ok_and(|current| current == owner)
        })?;
        for (token, kind) in [
            (ticket.session().refresh_token(), TokenType::Refresh),
            (Some(access), TokenType::Access),
        ] {
            if let Some(token) = token
                && keycloak_revocation::revoke(
                    &config.gateway,
                    keycloak_revocation::Client {
                        realm: &config.realm,
                        client_id: &config.client_id,
                        secret: config.secret.as_deref(),
                    },
                    token,
                    kind,
                    || true,
                )
                .is_err()
            {
                return Ok(failure(503, "logout_provider_unconfirmed"));
            }
        }
        match store.finish_revocation(ticket) {
            Ok(()) => (),
            Err(crate::sessions::Error::Conflict) => {
                return Ok(failure(409, "logout_session_changed"));
            }
            Err(_) => return Ok(failure(503, "logout_local_unconfirmed")),
        }
        command(&mut c, "COMMIT", Transaction::Idle)?;
        Ok(no_store(Response::json(
            200,
            &Value::Object(Object::from([
                ("success".into(), Value::Bool(true)),
                ("message".into(), Value::String("Logged out".into())),
            ])),
        )))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Forbidden) => failure(403, "logout_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_logout"),
        Err(_) => failure(503, "logout_unavailable"),
    }
}
