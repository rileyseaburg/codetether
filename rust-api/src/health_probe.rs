//! Operator-bound HTTP health targets. Stored check URLs cannot choose a socket.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{io::Read, net::SocketAddr, time::Duration};

pub struct Targets {
    entries: Vec<Target>,
}
struct Target {
    tenant: String,
    url: String,
    path: String,
    address: SocketAddr,
    token: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
}

fn string<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 8192 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(Error::Invalid),
    }
}
impl Targets {
    pub fn from_env() -> Result<Option<Self>, Error> {
        let Some(path) = std::env::var_os("CODETETHER_HEALTH_HTTP_TARGETS_FILE") else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|_| Error::Unavailable)?
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        if bytes.len() > 65536 {
            return Err(Error::Invalid);
        }
        Self::parse(std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?).map(Some)
    }
    pub fn parse(source: &str) -> Result<Self, Error> {
        if source.len() > 65536 {
            return Err(Error::Invalid);
        }
        let Value::Array(values) = json::parse(source).map_err(|_| Error::Invalid)? else {
            return Err(Error::Invalid);
        };
        if values.is_empty() || values.len() > 64 {
            return Err(Error::Invalid);
        }
        let mut entries: Vec<Target> = Vec::new();
        for value in values {
            let Value::Object(row) = value else {
                return Err(Error::Invalid);
            };
            if row.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "tenant_id" | "url" | "path" | "address" | "token"
                )
            }) {
                return Err(Error::Invalid);
            }
            let tenant = string(&row, "tenant_id")?.to_owned();
            let url = string(&row, "url")?.to_owned();
            if !(url.starts_with("http://") || url.starts_with("https://")) || url.contains('#') {
                return Err(Error::Invalid);
            }
            let path = string(&row, "path")?.to_owned();
            if !path.starts_with('/')
                || path.starts_with("//")
                || path.bytes().any(|b| b <= 32 || b >= 127 || b == b'#')
            {
                return Err(Error::Invalid);
            }
            let address: SocketAddr = string(&row, "address")?
                .parse()
                .map_err(|_| Error::Invalid)?;
            if !address.ip().is_loopback() || address.port() == 0 {
                return Err(Error::Invalid);
            }
            let token = match row.get("token") {
                None => None,
                Some(Value::String(s)) => {
                    LocalClient::new(address, Duration::from_secs(1))
                        .and_then(|c| c.with_bearer(s))
                        .map_err(|_| Error::Invalid)?;
                    Some(s.clone())
                }
                _ => return Err(Error::Invalid),
            };
            if entries.iter().any(|t| t.tenant == tenant && t.url == url) {
                return Err(Error::Invalid);
            }
            entries.push(Target {
                tenant,
                url,
                path,
                address,
                token,
            });
        }
        Ok(Self { entries })
    }
    pub fn evaluate(&self, tenant: &str, config: Option<&Value>) -> (&'static str, Value) {
        let failure = |message: &str| {
            (
                "failed",
                Value::Object(Object::from([(
                    "error".into(),
                    Value::String(message.into()),
                )])),
            )
        };
        let Some(Value::Object(config)) = config else {
            return failure("Invalid HTTP check configuration");
        };
        let Ok(url) = string(config, "url") else {
            return failure("Invalid HTTP check URL");
        };
        let Some(target) = self
            .entries
            .iter()
            .find(|t| t.tenant == tenant && t.url == url)
        else {
            return failure("HTTP check target is not configured for this tenant");
        };
        let method = match config.get("method") {
            None => "GET".to_owned(),
            Some(Value::String(s)) => s.to_ascii_uppercase(),
            _ => return failure("Invalid HTTP check method"),
        };
        if !matches!(method.as_str(), "GET" | "POST" | "HEAD") {
            return failure("Unsupported HTTP check method");
        }
        let integer = |key: &str, default: u64| match config.get(key) {
            None => Some(default),
            Some(Value::Number(n)) => n.as_str().parse::<u64>().ok(),
            _ => None,
        };
        let Some(expected) = integer("expected_status", 200).filter(|v| (200..=599).contains(v))
        else {
            return failure("Invalid expected status");
        };
        let Some(timeout) = integer("timeout_ms", 5000).filter(|v| (1..=10000).contains(v)) else {
            return failure("Invalid HTTP check timeout");
        };
        let mut client = match LocalClient::new(target.address, Duration::from_millis(timeout)) {
            Ok(c) => c,
            Err(_) => return failure("Invalid HTTP check target"),
        };
        if let Some(token) = &target.token {
            client = match client.with_bearer(token) {
                Ok(c) => c,
                Err(_) => return failure("Invalid HTTP check credential"),
            };
        }
        match client.health_status(&method, &target.path) {
            Ok(status) => {
                let mut result = Object::from([
                    ("status_code".into(), Value::from(u64::from(status))),
                    ("url".into(), Value::String(url.into())),
                ]);
                let state = if u64::from(status) == expected {
                    "healthy"
                } else if status < 500 {
                    "degraded"
                } else {
                    "failed"
                };
                if state != "healthy" {
                    result.insert("expected".into(), expected.into());
                }
                (state, Value::Object(result))
            }
            Err(crate::http::Error::Timeout) => (
                "failed",
                Value::Object(Object::from([
                    ("error".into(), Value::String("timeout".into())),
                    ("timeout_ms".into(), timeout.into()),
                    ("url".into(), Value::String(url.into())),
                ])),
            ),
            Err(_) => failure("HTTP check transport failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };
    #[test]
    fn status_probe_is_bounded_scoped_and_does_not_read_body_or_redirect() {
        for (status, expected, state) in [
            (200, 200, "healthy"),
            (302, 200, "degraded"),
            (503, 200, "failed"),
            (503, 503, "healthy"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    request.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                assert!(request.starts_with("POST /probe HTTP/1.1\r\n"));
                assert!(request.contains("Authorization: Bearer test-token\r\n"));
                write!(socket, "HTTP/1.1 {status} Test\r\nLocation: https://untrusted.invalid/\r\nContent-Length: 999999999\r\n\r\n").unwrap();
            });
            let targets = Targets::parse(&format!(r#"[{{"tenant_id":"a","url":"https://service.invalid/health","address":"{address}","path":"/probe","token":"test-token"}}]"#)).unwrap();
            let config = json::parse(&format!(r#"{{"url":"https://service.invalid/health","method":"post","expected_status":{expected}}}"#)).unwrap();
            assert_eq!(targets.evaluate("b", Some(&config)).0, "failed");
            assert_eq!(targets.evaluate("a", Some(&config)).0, state);
            server.join().unwrap();
        }
    }
    #[test]
    fn invalid_configuration_cannot_select_an_outbound_destination() {
        for source in [
            "[]",
            r#"[{"tenant_id":"a","url":"https://x/","address":"192.0.2.1:80","path":"/"}]"#,
            r#"[{"tenant_id":"a","url":"https://x/","address":"127.0.0.1:80","path":"//x"}]"#,
            r#"[{"tenant_id":"a","url":"https://x/","address":"127.0.0.1:80","path":"/","token":"bad\r\nheader"}]"#,
        ] {
            assert!(Targets::parse(source).is_err());
        }
        let targets = Targets::parse(
            r#"[{"tenant_id":"a","url":"https://x/","address":"127.0.0.1:1","path":"/"}]"#,
        )
        .unwrap();
        for config in [
            r#"{"url":"https://other/"}"#,
            r#"{"url":"https://x/","method":"DELETE"}"#,
            r#"{"url":"https://x/","timeout_ms":0}"#,
            r#"{"url":"https://x/","timeout_ms":10001}"#,
            r#"{"url":"https://x/","expected_status":99}"#,
        ] {
            assert_eq!(
                targets.evaluate("a", Some(&json::parse(config).unwrap())).0,
                "failed"
            );
        }
    }
}
