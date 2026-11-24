//! Explicit additive Keycloak client redirect administration.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    keycloak_admin::valid_realm,
};

fn read(client: &LocalClient, path: &str) -> Result<Value, &'static str> {
    let r = client
        .get_json(path)
        .map_err(|_| "Keycloak read unavailable")?;
    if r.status != 200 {
        return Err("Keycloak read rejected");
    }
    json::parse(std::str::from_utf8(&r.body).map_err(|_| "invalid Keycloak response")?)
        .map_err(|_| "invalid Keycloak response")
}
fn strings(o: &Object, key: &str) -> Result<Vec<String>, &'static str> {
    let values = match o.get(key) {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) if a.len() <= 4096 => a,
        _ => return Err("invalid client redirect configuration"),
    };
    values
        .iter()
        .map(|v| match v {
            Value::String(s) if s.len() <= 8192 && !s.chars().any(char::is_control) => {
                Ok(s.clone())
            }
            _ => Err("invalid client redirect configuration"),
        })
        .collect()
}
/// Origins are exact HTTP(S) authorities, never wildcard or path expressions.
pub fn valid_origin(origin: &str) -> bool {
    let Some(authority) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };
    if authority.is_empty() || authority.len() > 320 {
        return false;
    }
    if let Some(stripped) = authority.strip_prefix('[') {
        let Some((host, suffix)) = stripped.split_once(']') else {
            return false;
        };
        return host.parse::<std::net::Ipv6Addr>().is_ok()
            && (suffix.is_empty() || suffix.strip_prefix(':').is_some_and(port));
    }
    let (host, p) = authority
        .split_once(':')
        .map_or((authority, None), |(h, p)| (h, Some(p)));
    !host.is_empty()
        && host.split('.').all(|s| {
            !s.is_empty()
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && p.is_none_or(port)
}
fn port(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u16>().is_ok_and(|p| p > 0)
}
fn object(v: Value) -> Result<Object, &'static str> {
    match v {
        Value::Object(o) => Ok(o),
        _ => Err("invalid Keycloak client"),
    }
}
fn identity(o: &Object, id: &str, name: &str) -> bool {
    o.get("id") == Some(&Value::String(id.into()))
        && o.get("clientId") == Some(&Value::String(name.into()))
}
/// No automatic retry after PUT; administrators must serialize client edits.
/// Only URI arrays are returned, never the client secret or full representation.
pub fn update(
    client: &LocalClient,
    realm: &str,
    name: &str,
    origins: &[String],
    apply: bool,
) -> Result<Object, &'static str> {
    if !valid_realm(realm)
        || !valid_realm(name)
        || origins.is_empty()
        || origins.len() > 64
        || !origins.iter().all(|s| valid_origin(s))
    {
        return Err("invalid realm, client or origin");
    }
    let root = format!("/admin/realms/{realm}/clients");
    let Value::Array(clients) = read(
        client,
        &format!("{root}?clientId={name}&search=false&max=2"),
    )?
    else {
        return Err("invalid client lookup");
    };
    let [Value::Object(found)] = clients.as_slice() else {
        return Err("client lookup must have exactly one match");
    };
    let Some(Value::String(id)) = found.get("id") else {
        return Err("invalid client identity");
    };
    if !valid_realm(id) || !identity(found, id, name) {
        return Err("client identity mismatch");
    }
    let path = format!("{root}/{id}");
    let mut current = object(read(client, &path)?)?;
    if !identity(&current, id, name) {
        return Err("client identity mismatch");
    }
    let before_redirects = strings(&current, "redirectUris")?;
    let before_origins = strings(&current, "webOrigins")?;
    let mut redirects = before_redirects.clone();
    let mut web = before_origins.clone();
    for origin in origins {
        let redirect = format!("{origin}/api/auth/*");
        if !redirects.contains(&redirect) {
            redirects.push(redirect);
        }
        if !web.contains(origin) {
            web.push(origin.clone());
        }
    }
    if redirects.len() > 4096 || web.len() > 4096 {
        return Err("client redirect configuration exceeds limit");
    }
    let changed = redirects != before_redirects || web != before_origins;
    let values = |s: &[String]| Value::Array(s.iter().cloned().map(Value::String).collect());
    if apply && changed {
        current.insert("redirectUris".into(), values(&redirects));
        current.insert("webOrigins".into(), values(&web));
        let r = client
            .put_json(&path, json::encode(&Value::Object(current)).as_bytes())
            .map_err(|_| "Keycloak update outcome unknown; inspect before retrying")?;
        if r.status != 204 {
            return Err("Keycloak update did not confirm success; inspect before retrying");
        }
        let verified =
            object(read(client, &path).map_err(|_| "Keycloak update verification unavailable")?)?;
        let verified_redirects = strings(&verified, "redirectUris")?;
        let verified_origins = strings(&verified, "webOrigins")?;
        if !identity(&verified, id, name)
            || !redirects.iter().all(|s| verified_redirects.contains(s))
            || !web.iter().all(|s| verified_origins.contains(s))
        {
            return Err("Keycloak update verification failed");
        }
    }
    Ok(Object::from([
        ("applied".into(), Value::Bool(apply)),
        ("changed".into(), Value::Bool(changed)),
        ("redirectUris".into(), values(&redirects)),
        ("webOrigins".into(), values(&web)),
    ]))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origins_are_exact_authorities() {
        for s in [
            "https://192.168.50.101:3004",
            "http://localhost:3001",
            "https://example.com",
            "http://[::1]:3001",
        ] {
            assert!(valid_origin(s), "{s}");
        }
        for s in [
            "https://*",
            "https://example.com/path",
            "https://u:p@host",
            "https://example.com?x",
            "http://localhost:0",
            "http://localhost:65536",
            "https://.example.com",
            "https://host\n",
            "https://[::1]bad",
        ] {
            assert!(!valid_origin(s), "{s}");
        }
    }
}
