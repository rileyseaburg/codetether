//! Native, bounded health probes. Upstream TLS/authentication belongs to configured gateways.
use super::{
    admin_directory::authorize,
    execution_claim::Error,
    execution_rest::{failure, no_store},
    loop_http::Services,
};
use crate::{
    http::{Request, Response, client::LocalClient},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
    redis::{Client, Endpoint, Reply},
};
use std::{net::SocketAddr, time::Duration};
pub const PATH: &str = "/v1/admin/health";
#[derive(Default)]
pub struct Config {
    pub keycloak: Option<(LocalClient, String)>,
    pub kubernetes: Option<LocalClient>,
    pub stripe: Option<LocalClient>,
    pub redis: Option<Client>,
}
impl Config {
    pub fn from_environment() -> Result<Self, Error> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let gateway = |prefix: &str| -> Result<Option<LocalClient>, Error> {
            let address = get(&format!("{prefix}_ADDR"));
            let token = get(&format!("{prefix}_TOKEN"));
            match (address, token) {
                (None, None) => Ok(None),
                (Some(a), Some(t)) => {
                    let a: SocketAddr = a.parse().map_err(|_| Error::Invalid)?;
                    if a.port() == 0 {
                        return Err(Error::Invalid);
                    }
                    Ok(Some(
                        LocalClient::new(a, Duration::from_secs(5))
                            .map_err(|_| Error::Invalid)?
                            .with_bearer(&t)
                            .map_err(|_| Error::Invalid)?,
                    ))
                }
                _ => Err(Error::Invalid),
            }
        };
        let keycloak = if let Some(client) = gateway("CODETETHER_KEYCLOAK_ADMIN_GATEWAY")? {
            let realm = get("KEYCLOAK_REALM").ok_or(Error::Invalid)?;
            if realm.is_empty()
                || realm.len() > 256
                || !realm
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                return Err(Error::Invalid);
            }
            Some((client, realm))
        } else {
            None
        };
        let redis = if let Some(address) = get("CODETETHER_ADMIN_REDIS_ADDR") {
            let address: SocketAddr = address.parse().map_err(|_| Error::Invalid)?;
            if address.port() == 0 {
                return Err(Error::Invalid);
            }
            let mut c = Client::new(Endpoint::Tcp(address)).map_err(|_| Error::Invalid)?;
            let user = get("CODETETHER_ADMIN_REDIS_USERNAME");
            if let Some(password) = get("CODETETHER_ADMIN_REDIS_PASSWORD") {
                if password.is_empty() {
                    return Err(Error::Invalid);
                }
                c = c.credentials(user, password);
            } else if user.is_some() {
                return Err(Error::Invalid);
            }
            Some(c)
        } else {
            if get("CODETETHER_ADMIN_REDIS_USERNAME").is_some()
                || get("CODETETHER_ADMIN_REDIS_PASSWORD").is_some()
            {
                return Err(Error::Invalid);
            }
            None
        };
        Ok(Self {
            keycloak,
            kubernetes: gateway("CODETETHER_KUBE_GATEWAY")?,
            stripe: gateway("CODETETHER_STRIPE_GATEWAY")?,
            redis,
        })
    }
}
fn object(client: &LocalClient, path: &str) -> Option<Object> {
    let reply = client.get_json(path).ok()?;
    if reply.status != 200 || reply.body.len() > 262144 {
        return None;
    }
    match json::parse(std::str::from_utf8(&reply.body).ok()?).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}
fn text<'a>(object: &'a Object, key: &str) -> Option<&'a str> {
    match object.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn external(config: &Config) -> Object {
    std::thread::scope(|scope| {
        let keycloak = scope.spawn(|| match &config.keycloak {
            None => "not_configured",
            Some((c, realm)) => {
                if object(c, &format!("/admin/realms/{realm}"))
                    .is_some_and(|o| text(&o, "realm") == Some(realm.as_str()))
                {
                    "healthy"
                } else {
                    "degraded"
                }
            }
        });
        let kubernetes = scope.spawn(|| match &config.kubernetes {
            None => "disabled",
            Some(c) => {
                if object(c, "/version").is_some_and(|o| {
                    text(&o, "gitVersion").is_some_and(|s| s.starts_with('v') && s.len() > 1)
                }) {
                    "healthy"
                } else {
                    "down"
                }
            }
        });
        let stripe = scope.spawn(|| match &config.stripe {
            None => "not_configured",
            Some(c) => {
                if object(c, "/v1/account").is_some_and(|o| {
                    text(&o, "object") == Some("account")
                        && text(&o, "id").is_some_and(|s| s.starts_with("acct_") && s.len() > 5)
                }) {
                    "healthy"
                } else {
                    "degraded"
                }
            }
        });
        let redis = scope.spawn(|| match &config.redis {
            None => "disabled",
            Some(c) => {
                if c.command(&[b"PING"]) == Ok(Reply::Simple(b"PONG".to_vec())) {
                    "healthy"
                } else {
                    "down"
                }
            }
        });
        Object::from([
            (
                "keycloak".into(),
                Value::String(keycloak.join().unwrap_or("degraded").into()),
            ),
            (
                "kubernetes".into(),
                Value::String(kubernetes.join().unwrap_or("down").into()),
            ),
            (
                "stripe".into(),
                Value::String(stripe.join().unwrap_or("degraded").into()),
            ),
            (
                "redis".into(),
                Value::String(redis.join().unwrap_or("down").into()),
            ),
        ])
    })
}
pub fn snapshot(
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: &Config,
) -> Result<Object, Error> {
    authorize(identity, &services)?;
    let database = services
        .database
        .connect()
        .ok()
        .and_then(|mut c| c.query("SELECT 1::text", &[]).ok())
        .is_some_and(|r| r.rows == vec![vec![Some("1".into())]]);
    let mut out = external(config);
    out.insert(
        "database".into(),
        Value::String(if database { "healthy" } else { "down" }.into()),
    );
    Ok(out)
}
pub fn handle(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    config: &Config,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return denied(e);
    }
    if request.method != "GET" {
        let mut r = failure(405, "method_not_allowed");
        r.headers.push(("Allow".into(), "GET".into()));
        return r;
    }
    if request.target != PATH || !request.body.is_empty() {
        return failure(422, "invalid_health_request");
    }
    match snapshot(identity, services, config) {
        Ok(data) => no_store(Response::json(200, &Value::Object(data))),
        Err(e) => denied(e),
    }
}
fn denied(e: Error) -> Response {
    failure(
        if e == Error::Forbidden { 403 } else { 503 },
        "admin_health_unavailable",
    )
}
pub fn from_environment(
    request: &Request,
    identity: &impl IdentityVerifier,
    services: Services<'_>,
) -> Response {
    if let Err(e) = authorize(identity, &services) {
        return denied(e);
    }
    match Config::from_environment() {
        Ok(c) => handle(request, identity, services, &c),
        Err(_) => failure(503, "invalid_admin_health_configuration"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    #[test]
    fn configurations_reject_partial_credentials_and_remote_plaintext() {
        for values in [
            vec![("CODETETHER_KUBE_GATEWAY_ADDR", "127.0.0.1:80")],
            vec![
                ("CODETETHER_KUBE_GATEWAY_ADDR", "192.168.1.2:80"),
                ("CODETETHER_KUBE_GATEWAY_TOKEN", "secret"),
            ],
            vec![("CODETETHER_ADMIN_REDIS_USERNAME", "user")],
            vec![("CODETETHER_ADMIN_REDIS_ADDR", "192.168.1.2:6379")],
            vec![
                ("CODETETHER_KEYCLOAK_ADMIN_GATEWAY_ADDR", "127.0.0.1:80"),
                ("CODETETHER_KEYCLOAK_ADMIN_GATEWAY_TOKEN", "secret"),
                ("KEYCLOAK_REALM", "../bad"),
            ],
        ] {
            assert!(
                Config::from_lookup(|k| values
                    .iter()
                    .find(|(key, _)| *key == k)
                    .map(|(_, v)| v.to_string()))
                .is_err()
            );
        }
        assert!(Config::from_lookup(|_| None).is_ok());
    }
    #[test]
    fn validates_real_protocol_responses_without_returning_upstream_payloads() {
        for healthy in [true, false] {
            std::thread::scope(|scope| {
                let server = |path: &'static str, good: &'static str| {
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    let client =
                        LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                            .unwrap()
                            .with_bearer("gateway-secret")
                            .unwrap();
                    scope.spawn(move || {
                        let (mut socket, _) = listener.accept().unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut bytes = Vec::new();
                        while !bytes.ends_with(b"\r\n\r\n") {
                            let mut b = [0];
                            socket.read_exact(&mut b).unwrap();
                            bytes.push(b[0]);
                        }
                        let request = String::from_utf8(bytes).unwrap();
                        assert!(request.starts_with(&format!("GET {path} HTTP/1.1")));
                        assert!(request.contains("Authorization: Bearer gateway-secret"));
                        let body = if healthy {
                            good
                        } else {
                            r#"{"wrong":"sensitive-error"}"#
                        };
                        write!(
                            socket,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .unwrap();
                    });
                    client
                };
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let redis = Client::new(Endpoint::Tcp(listener.local_addr().unwrap())).unwrap();
                scope.spawn(move || {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = [0; 14];
                    socket.read_exact(&mut request).unwrap();
                    assert_eq!(&request, b"*1\r\n$4\r\nPING\r\n");
                    socket
                        .write_all(if healthy { b"+PONG\r\n" } else { b"+NOPE\r\n" })
                        .unwrap();
                });
                let config = Config {
                    keycloak: Some((
                        server(
                            "/admin/realms/test",
                            r#"{"realm":"test","private":"hidden"}"#,
                        ),
                        "test".into(),
                    )),
                    kubernetes: Some(server("/version", r#"{"gitVersion":"v1.36.0"}"#)),
                    stripe: Some(server(
                        "/v1/account",
                        r#"{"id":"acct_test","object":"account","private":"hidden"}"#,
                    )),
                    redis: Some(redis),
                };
                let out = external(&config);
                for (key, bad) in [
                    ("keycloak", "degraded"),
                    ("kubernetes", "down"),
                    ("stripe", "degraded"),
                    ("redis", "down"),
                ] {
                    assert_eq!(
                        out.get(key),
                        Some(&Value::String(if healthy { "healthy" } else { bad }.into()))
                    );
                }
            });
        }
    }
}
