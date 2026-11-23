//! Bounded automation creation contract; no network I/O during validation.
use super::execution_claim::Error;
use crate::{
    http::Request,
    json::{self, Object, Value},
};
pub(super) fn parse(request: &Request) -> Result<Object, Error> {
    if request.target.contains('?') || request.body.len() > 65536 {
        return Err(Error::Invalid);
    }
    let headers: Vec<_> = request.header_values("content-type").collect();
    if headers.len() != 1
        || !std::str::from_utf8(headers[0]).is_ok_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(Error::Invalid);
    }
    let Value::Object(mut v) =
        json::parse(std::str::from_utf8(&request.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    if v.keys().any(|k| {
        !matches!(
            k.as_str(),
            "title"
                | "description"
                | "agent_type"
                | "model"
                | "codebase_id"
                | "priority"
                | "webhook_url"
                | "notify_email"
        )
    }) {
        return Err(Error::Invalid);
    }
    for (key, min, max) in [("title", 1, 200), ("description", 10, 10000)] {
        let Some(Value::String(s)) = v.get(key) else {
            return Err(Error::Invalid);
        };
        if !(min..=max).contains(&s.chars().count()) || s.contains('\0') {
            return Err(Error::Invalid);
        }
    }
    for (key, default) in [
        ("agent_type", "build"),
        ("model", "default"),
        ("codebase_id", "global"),
    ] {
        if !v.contains_key(key) {
            v.insert(key.into(), Value::String(default.into()));
        }
    }
    let Value::Object(catalog) =
        json::parse(include_str!("automation_info.json")).map_err(|_| Error::Unavailable)?
    else {
        return Err(Error::Unavailable);
    };
    for (key, list) in [("agent_type", "agent_types"), ("model", "models")] {
        let Some(Value::Array(allowed)) = catalog.get(list) else {
            return Err(Error::Unavailable);
        };
        if !v.get(key).is_some_and(|value| allowed.contains(value)) {
            return Err(Error::Invalid);
        }
    }
    if !matches!(v.get("codebase_id"),Some(Value::String(s)) if !s.is_empty()&&s.len()<=1024&&!s.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    if !v.contains_key("priority") {
        v.insert("priority".into(), Value::from(0_u64));
    }
    if !matches!(v.get("priority"),Some(Value::Number(n)) if n.as_str().parse::<u32>().is_ok_and(|n|n<=100))
    {
        return Err(Error::Invalid);
    }
    for key in ["webhook_url", "notify_email"] {
        if !v.contains_key(key) {
            v.insert(key.into(), Value::Null);
        }
        match v.get(key) {
            Some(Value::Null) => (),
            Some(Value::String(s))
                if if key == "webhook_url" {
                    callback(s)
                } else {
                    crate::notifications::email::address(s).is_ok()
                } => {}
            _ => return Err(Error::Invalid),
        }
    }
    Ok(v)
}
pub(super) fn callback(s: &str) -> bool {
    if s.len() > 2048
        || !s.is_ascii()
        || s.bytes().any(|b| b <= 32 || b == 127)
        || s.contains(['\\', '#'])
    {
        return false;
    }
    let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = if let Some(v) = authority.strip_prefix('[') {
        let Some((host, tail)) = v.split_once(']') else {
            return false;
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        (
            host,
            if tail.is_empty() {
                None
            } else if let Some(p) = tail.strip_prefix(':') {
                Some(p)
            } else {
                return false;
            },
        )
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if !host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            return false;
        }
        (host, port)
    };
    !host.is_empty() && port.is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n > 0))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request(body: &str) -> Request {
        Request {
            method: "POST".into(),
            target: "/v1/automation/tasks".into(),
            body: body.as_bytes().to_vec(),
            headers: vec![crate::http::Header {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            trailers: vec![],
        }
    }
    #[test]
    fn defaults_and_validation() {
        let input = parse(&request(
            r#"{"title":"Build","description":"Build the thing"}"#,
        ))
        .unwrap();
        assert_eq!(input["model"], Value::String("default".into()));
        assert_eq!(input["codebase_id"], Value::String("global".into()));
        for extra in [
            r#", "tenant_id":"other""#,
            r#", "priority":101"#,
            r#", "model":"unknown""#,
            r#", "webhook_url":"file:///etc/passwd""#,
            r#", "notify_email":"broken""#,
        ] {
            assert!(
                parse(&request(&format!(
                    r#"{{"title":"Build","description":"Build the thing"{extra}}}"#
                )))
                .is_err()
            );
        }
        assert!(parse(&request(r#"{"title":"","description":"short"}"#)).is_err());
    }
    #[test]
    fn callback_addresses_are_bounded_and_unambiguous() {
        for v in [
            "https://example.com/callback?key=x",
            "http://localhost:3000/hook",
            "http://[::1]:8000/hook",
        ] {
            assert!(callback(v), "{v}");
        }
        for v in [
            "https://user:pass@example.com/",
            "https://example.com:0/",
            "https://example.com/#fragment",
            "https://bad_host/",
            "http://example.com/\r\nHost:other",
            "https://[invalid]/",
        ] {
            assert!(!callback(v), "{v}");
        }
    }
}
