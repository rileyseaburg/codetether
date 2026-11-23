//! Authenticated metadata reads over durable login and workspace session stores.
use super::{
    execution_claim::{Error, text},
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response},
    json::{self, Object, Value},
    policy::{Rule, access::IdentityVerifier, input::build_input},
    sessions::SessionStore,
    timestamp::Timestamp,
};
pub fn recognizes(path: &str) -> bool {
    matches!(
        path,
        "/v1/auth/sessions" | "/v1/auth/session" | "/v1/auth/sync"
    )
}
pub fn configured_store() -> Result<SessionStore, Error> {
    Ok(SessionStore::new(configured_client()?))
}
pub(super) fn configured_client() -> Result<crate::redis::Client, Error> {
    use crate::redis::{Client, Endpoint};
    let address = std::env::var("CODETETHER_SESSION_REDIS_ADDR").ok();
    let socket = std::env::var("CODETETHER_SESSION_REDIS_SOCKET").ok();
    let endpoint = match (address, socket) {
        (Some(address), None) => {
            let address: std::net::SocketAddr = address.parse().map_err(|_| Error::Unavailable)?;
            if address.port() == 0 {
                return Err(Error::Unavailable);
            }
            Endpoint::Tcp(address)
        }
        #[cfg(unix)]
        (None, Some(socket)) if std::path::Path::new(&socket).is_absolute() => {
            Endpoint::Unix(socket.into())
        }
        _ => return Err(Error::Unavailable),
    };
    let mut client = Client::new(endpoint).map_err(|_| Error::Unavailable)?;
    let username = std::env::var("REDIS_USERNAME").ok();
    if let Ok(password) = std::env::var("REDIS_PASSWORD") {
        client = client.credentials(username, password);
    } else if username.is_some() {
        return Err(Error::Unavailable);
    }
    if let Ok(db) = std::env::var("CODETETHER_SESSION_REDIS_DATABASE") {
        client = client.database(db.parse().map_err(|_| Error::Unavailable)?);
    }
    Ok(client)
}
fn subject(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
) -> Result<(String, String), Error> {
    let user = identity.verify().map_err(|_| Error::Forbidden)?;
    let input = build_input(&user, "sessions:read", &Object::new(), services.roles)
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
        ("type".into(), Value::String("user_sessions".into())),
        ("owner_id".into(), Value::String(id.into())),
        ("tenant_id".into(), Value::String(tenant.into())),
    ]);
    let input = build_input(&user, "sessions:read", &resource, services.roles)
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
    now: &Timestamp,
) -> Response {
    let result = (|| {
        let owner = subject(identity, &services)?;
        if request.method != "GET" {
            let mut r = failure(405, "method_not_allowed");
            r.headers.push(("Allow".into(), "GET".into()));
            return Ok(r);
        }
        if !request.body.is_empty() {
            return Err(Error::Invalid);
        }
        let query = request.target.split_once('?').map(|(_, q)| q);
        let argument = match request.path() {
            "/v1/auth/sessions" => {
                if query.is_some() {
                    return Err(Error::Invalid);
                }
                None
            }
            "/v1/auth/session" | "/v1/auth/sync" => {
                let (key, value) = query
                    .ok_or(Error::Invalid)?
                    .split_once('=')
                    .ok_or(Error::Invalid)?;
                let expected = if request.path() == "/v1/auth/sync" {
                    "user_id"
                } else {
                    "session_id"
                };
                if key != expected || value.contains('&') {
                    return Err(Error::Invalid);
                }
                let value = crate::conversations::session_listing_http::decode(value)
                    .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
                    .ok_or(Error::Invalid)?;
                if expected == "user_id" && value != owner.0 {
                    return Err(Error::Forbidden);
                }
                Some(value)
            }
            _ => return Err(Error::Invalid),
        };
        // Check active database ownership independently of stored login metadata.
        let mut c = services
            .database
            .connect()
            .map_err(|_| Error::Unavailable)?;
        super::execution_claim::command(&mut c, "BEGIN", super::Transaction::InTransaction)?;
        c.batch("SET LOCAL statement_timeout='15s'")
            .map_err(|_| Error::Unavailable)?;
        if super::execution_claim::one(&mut c,"SELECT jsonb_build_object('id',id) FROM users WHERE id=$1 AND tenant_id=$2 AND status='active' FOR SHARE",&[Some(&owner.0),Some(&owner.1)])?.is_none(){return Ok(failure(404,"user_not_found"))}
        let sessions = store
            .for_owner(&owner.0, &owner.1, now)
            .map_err(|_| Error::Unavailable)?;
        let payload = if request.path() == "/v1/auth/session" {
            let Some(session) = sessions
                .iter()
                .find(|s| Some(s.id()) == argument.as_deref())
            else {
                return Ok(failure(404, "session_not_found"));
            };
            session.public_value()
        } else {
            let count = Value::from(sessions.len() as u64);
            let mut result = Object::from([(
                "sessions".into(),
                Value::Array(sessions.iter().map(|s| s.public_value()).collect()),
            )]);
            if request.path() == "/v1/auth/sessions" {
                result.insert("count".into(), count);
            } else {
                // Component reads each check their own permission and tenant scope.
                let encode = owner
                    .0
                    .bytes()
                    .map(|b| format!("%{b:02X}"))
                    .collect::<String>();
                for (suffix, key) in [
                    ("workspaces", "codebases"),
                    ("agent-sessions", "agent_sessions"),
                ] {
                    let req = Request {
                        method: "GET".into(),
                        target: format!("/v1/auth/user/{encode}/{suffix}"),
                        headers: vec![],
                        trailers: vec![],
                        body: vec![],
                    };
                    let svc = Services {
                        database: services.database,
                        opa: services.opa,
                        roles: services.roles,
                    };
                    let response = if suffix == "workspaces" {
                        super::user_workspaces::handle(&req, identity, svc)
                    } else {
                        super::user_agent_sessions::handle(&req, identity, svc)
                    };
                    if response.status != 200 {
                        return Ok(response);
                    }
                    let value = json::parse(
                        std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?,
                    )
                    .map_err(|_| Error::Unavailable)?;
                    result.insert(key.into(), value);
                }
                result.insert("user_id".into(), Value::String(owner.0.clone()));
                result.insert("active_devices".into(), count);
                result.insert("synced_at".into(), Value::String(now.isoformat()));
            }
            Value::Object(result)
        };
        if subject(identity, &services)? != owner {
            return Err(Error::Forbidden);
        }
        super::execution_claim::command(&mut c, "COMMIT", super::Transaction::Idle)?;
        Ok(no_store(Response::json(200, &payload)))
    })();
    match result {
        Ok(r) => r,
        Err(Error::Forbidden) => failure(403, "session_read_forbidden"),
        Err(Error::Invalid) => failure(422, "invalid_session_read"),
        Err(_) => failure(503, "session_store_unavailable"),
    }
}
