//! Opaque read-only Forgejo access using fresh Kubernetes/Vault authentication.
use crate::{
    http::client::{ClientResponse, LocalClient},
    json::{self, Object, Value},
};
use std::{io::Read, net::SocketAddr, time::Duration};

pub struct Config {
    pub vault: SocketAddr,
    pub forgejo: SocketAddr,
    pub api_base: String,
    pub auth_mount: String,
    pub role: String,
    pub jwt_path: std::path::PathBuf,
    pub secret_path: String,
}
fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && path.split('/').all(|s| {
            !s.is_empty()
                && !matches!(s, "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}
fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value, &'static str> {
    match value {
        Value::Object(o) => o.get(key).ok_or("invalid credential response"),
        _ => Err("invalid credential response"),
    }
}
fn string(value: &Value) -> Result<&str, &'static str> {
    match value {
        Value::String(s) if !s.is_empty() => Ok(s),
        _ => Err("invalid credential response"),
    }
}
fn response(value: ClientResponse) -> Result<Value, &'static str> {
    if value.status != 200 {
        return Err("credential request rejected");
    }
    json::parse(std::str::from_utf8(&value.body).map_err(|_| "invalid credential response")?)
        .map_err(|_| "invalid credential response")
}
/// Restrict raw paths too: gateways must not decode an encoded path differently.
/// Query values may be encoded, but never controls, fragments or backslashes.
pub fn scoped_path(path: &str, repo: &str) -> bool {
    if repo.split('/').count() != 2
        || !safe_path(repo)
        || path.len() > 8192
        || !path.bytes().all(|b| (33..=126).contains(&b))
        || path.contains(['#', '\\'])
    {
        return false;
    }
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let root = format!("/repos/{repo}");
    if route != root && !route.starts_with(&(root + "/")) {
        return false;
    }
    if !safe_path(route.trim_start_matches('/')) {
        return false;
    }
    let bytes = query.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return false;
            }
            let Some(a) = (bytes[i + 1] as char).to_digit(16) else {
                return false;
            };
            let Some(b) = (bytes[i + 2] as char).to_digit(16) else {
                return false;
            };
            if matches!(a * 16 + b, 0..=31 | 127) {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    true
}
impl Config {
    pub fn read(&self, path: &str) -> Result<Vec<u8>, &'static str> {
        if !safe_path(&self.auth_mount)
            || !safe_path(&self.secret_path)
            || self.role.is_empty()
            || self.role.len() > 1024
            || self.role.chars().any(char::is_control)
            || !self.api_base.starts_with("https://")
            || self.api_base.len() > 2048
            || self.api_base.bytes().any(|b| !(33..=126).contains(&b))
        {
            return Err("invalid review configuration");
        }
        let vault = LocalClient::new(self.vault, Duration::from_secs(25))
            .map_err(|_| "invalid Vault gateway")?;
        let forgejo = LocalClient::new(self.forgejo, Duration::from_secs(25))
            .map_err(|_| "invalid Forgejo gateway")?;
        let mut jwt = String::new();
        std::fs::File::open(&self.jwt_path)
            .map_err(|_| "service account token unavailable")?
            .take(65537)
            .read_to_string(&mut jwt)
            .map_err(|_| "service account token unavailable")?;
        if jwt.len() > 65536 || jwt.trim().is_empty() {
            return Err("invalid service account token");
        }
        let body = json::encode(&Value::Object(Object::from([
            ("role".into(), Value::String(self.role.clone())),
            ("jwt".into(), Value::String(jwt.trim().into())),
        ])));
        let login = response(
            vault
                .post_json(
                    &format!("/v1/auth/{}/login", self.auth_mount),
                    body.as_bytes(),
                )
                .map_err(|_| "Vault authentication unavailable")?,
        )?;
        let token = string(field(field(&login, "auth")?, "client_token")?)?;
        let secret = response(
            vault
                .vault_json("GET", &format!("/v1/{}", self.secret_path), &[], token)
                .map_err(|_| "Vault credential unavailable")?,
        )?;
        let secret = field(field(&secret, "data")?, "data")?;
        if string(field(secret, "api_base")?)?.trim_end_matches('/')
            != self.api_base.trim_end_matches('/')
        {
            return Err("credential origin mismatch");
        }
        if !scoped_path(path, string(field(secret, "repo")?)?) {
            return Err("path outside credential repository");
        }
        let token = string(field(secret, "token")?)?;
        // The gateway maps / to the configured Forgejo API base (including /api/v1).
        let result = forgejo
            .with_token(token)
            .map_err(|_| "invalid Forgejo credential")?
            .get_bytes(path, 20_000_000)
            .map_err(|_| "Forgejo request unavailable")?;
        if result.status != 200 {
            return Err("Forgejo request rejected");
        }
        std::str::from_utf8(&result.body).map_err(|_| "invalid Forgejo text response")?;
        Ok(result.body)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_ambiguous_and_cross_repository_paths() {
        for path in [
            "/repos/a/b",
            "/repos/a/b/pulls/1.diff",
            "/repos/a/b/issues?limit=10&state=open",
        ] {
            assert!(scoped_path(path, "a/b"));
        }
        for path in [
            "//repos/a/b",
            "/repos/a/bad",
            "/repos/a/b/../c",
            "/repos/a/b/%2e%2e/c",
            "/repos/a/b//pulls",
            "https://elsewhere/repos/a/b",
            "/repos/a/b?x=%0a",
            "/repos/a/b?x=%",
            "/repos/a/b#fragment",
        ] {
            assert!(!scoped_path(path, "a/b"), "{path}");
        }
    }
}
