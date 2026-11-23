//! Public discovery describes implemented protocol operations, not credentials.
use super::{AgentCard, WireModel};
use crate::{
    http::{Request, Response},
    json::{self, Value},
};
use std::net::{IpAddr, SocketAddr};

pub struct Discovery(AgentCard);
impl Discovery {
    pub fn from_environment(bound: SocketAddr) -> Result<Self, String> {
        let base = match std::env::var("A2A_BASE_URL") {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) => format!("http://{bound}"),
            Err(_) => return Err("A2A_BASE_URL must be UTF-8".into()),
        };
        Self::new(&base)
    }
    pub fn new(base: &str) -> Result<Self, String> {
        let base = validate_base(base)?;
        let mut value = json::parse(r#"{
            "name":"CodeTether",
            "description":"Remote agent task execution. New text tasks require metadata.codetetherWorkspaceId for a tenant-owned workspace with an active worker. Supports asynchronous SendMessage, SendStreamingMessage, GetTask, ListTasks, CancelTask, and SubscribeToTask. Existing-context continuation, blocking SendMessage, and push notifications are not yet supported.",
            "version":"native",
            "supportedInterfaces":[],
            "capabilities":{"streaming":true,"pushNotifications":false,"extendedAgentCard":false},
            "defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],
            "securitySchemes":{"bearer":{"httpAuthSecurityScheme":{"scheme":"bearer","bearerFormat":"JWT","description":"Verified Keycloak user or SPIFFE workload JWT; tenant and OPA authorization apply."}}},
            "securityRequirements":[{"schemes":{"bearer":{"list":[]}}}],
            "skills":[{"id":"remote-execution","name":"Remote task execution","description":"Submit text work to an authorized workspace, query or subscribe to its results, and cancel queued tasks. Non-streaming submission requires configuration.returnImmediately=true.","tags":["tasks","agents","execution"]}]
        }"#).map_err(|_| "invalid built-in discovery card")?;
        let Value::Object(ref mut fields) = value else {
            unreachable!()
        };
        fields.insert(
            "version".into(),
            Value::String(env!("CARGO_PKG_VERSION").into()),
        );
        fields.insert(
            "supportedInterfaces".into(),
            Value::Array(vec![Value::Object(
                [
                    ("url".into(), Value::String(format!("{base}/v1/a2a"))),
                    ("protocolBinding".into(), Value::String("JSONRPC".into())),
                    (
                        "protocolVersion".into(),
                        Value::String(super::VERSION.into()),
                    ),
                ]
                .into(),
            )]),
        );
        AgentCard::from_value(&value)
            .map(Self)
            .map_err(|_| "invalid built-in discovery card".into())
    }
    pub fn card(&self) -> &AgentCard {
        &self.0
    }
    pub fn handle(&self, request: &Request) -> Option<Response> {
        if request.path() != "/.well-known/agent-card.json" {
            return None;
        }
        let mut response = if matches!(request.method.as_str(), "GET" | "HEAD") {
            Response::json(200, &self.0.to_value())
        } else {
            let mut response = Response::json(405, &Value::String("method_not_allowed".into()));
            response.headers.push(("Allow".into(), "GET, HEAD".into()));
            response
        };
        response
            .headers
            .push(("Cache-Control".into(), "no-store".into()));
        Some(response)
    }
}

fn validate_base(value: &str) -> Result<&str, String> {
    let invalid = || {
        "A2A_BASE_URL requires an HTTPS base URL or loopback HTTP URL, without credentials, query, or fragment".to_owned()
    };
    if value.len() > 2048
        || !value.is_ascii()
        || value
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(invalid());
    }
    let (scheme, rest) = value.split_once("://").ok_or_else(invalid)?;
    if !matches!(scheme, "https" | "http") || rest.contains(['@', '?', '#', '\\', '%']) {
        return Err(invalid());
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']').ok_or_else(invalid)?;
        let host = &authority[1..end];
        if !matches!(host.parse::<IpAddr>(), Ok(IpAddr::V6(_))) {
            return Err(invalid());
        }
        let tail = &authority[end + 1..];
        (
            host,
            if tail.is_empty() {
                None
            } else {
                Some(tail.strip_prefix(':').ok_or_else(invalid)?)
            },
        )
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if host.is_empty()
            || host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err(invalid());
        }
        (host, port)
    };
    if port.is_some_and(|p| {
        p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || !matches!(p.parse::<u16>(), Ok(1..))
    }) {
        return Err(invalid());
    }
    if scheme == "http"
        && host != "localhost"
        && !host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    {
        return Err(invalid());
    }
    if path.split('/').any(|part| matches!(part, "." | ".."))
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.~".contains(&b))
    {
        return Err(invalid());
    }
    Ok(value.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_addresses_are_bounded_and_unambiguous() {
        for base in [
            "http://127.0.0.1:8003",
            "http://[::1]:8003",
            "https://api.example.test/prefix/",
            "https://192.168.50.101:3004/api/dev-backend",
        ] {
            assert!(Discovery::new(base).is_ok(), "{base}");
        }
        for base in [
            "",
            "//api.test",
            "http://api.test",
            "https://user:pass@api.test",
            "https://api.test?token=secret",
            "https://api.test/#fragment",
            "https://api.test/../other",
            "https://api.test/%2e%2e",
            "https://api.test\\other",
            "https://api.test:0",
            "https://api.test:65536",
            "https://api.test:\n443",
            "https://[not-ip]",
            "https://-bad.test",
            "https://api.test:443:80",
        ] {
            assert!(Discovery::new(base).is_err(), "{base}");
        }
    }
    #[test]
    fn card_uses_configured_origin_and_only_advertises_native_capabilities() {
        let discovery = Discovery::new("https://api.example.test/prefix/").unwrap();
        let request = Request {
            method: "GET".into(),
            target: "/.well-known/agent-card.json".into(),
            headers: vec![crate::http::Header {
                name: "host".into(),
                value: b"attacker.test".to_vec(),
            }],
            trailers: vec![],
            body: vec![],
        };
        let response = discovery.handle(&request).unwrap();
        assert_eq!(response.status, 200);
        let body = std::str::from_utf8(&response.body).unwrap();
        assert!(body.contains("https://api.example.test/prefix/v1/a2a"));
        assert!(!body.contains("attacker.test"));
        let value = json::parse(body).unwrap();
        let card = AgentCard::from_value(&value).unwrap();
        let Value::Object(capabilities) = &card.fields()["capabilities"] else {
            panic!()
        };
        assert_eq!(capabilities["streaming"], Value::Bool(true));
        assert_eq!(capabilities["pushNotifications"], Value::Bool(false));
        let mut request = request;
        request.method = "POST".into();
        assert_eq!(discovery.handle(&request).unwrap().status, 405);
        request.target = "/other".into();
        assert!(discovery.handle(&request).is_none());
    }
}
