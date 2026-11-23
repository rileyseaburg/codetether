//! Versioned Git tokens scoped to a tenant, workspace, and exact HTTPS remote.
//! Callers supply live authorization; this module never infers trust from IDs.
pub mod import;

use crate::{
    git_remote::Remote,
    json::{Object, Value},
    timestamp::Timestamp,
    vault::{self, Store, Version},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Expired,
    Vault(vault::Error),
}
impl From<vault::Error> for Error {
    fn from(value: vault::Error) -> Self {
        Self::Vault(value)
    }
}
pub struct Binding<'a> {
    tenant: &'a str,
    workspace: &'a str,
    url: &'a str,
    key: String,
}
pub struct Token<'a> {
    pub value: &'a str,
    pub kind: &'a str,
    pub expires_at: Option<&'a str>,
}
/// Intentionally not Debug; only the authenticated HTTP delivery path serializes it.
pub struct Material(Object);
impl Material {
    pub fn into_value(self) -> Value {
        Value::Object(self.0)
    }
}
impl<'a> Binding<'a> {
    pub fn new(tenant: &'a str, workspace: &'a str, url: &'a str) -> Result<Self, Error> {
        if [tenant, workspace]
            .iter()
            .any(|v| v.is_empty() || v.len() > 1024 || v.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
        Remote::parse(url).map_err(|_| Error::Invalid)?;
        let scope = crate::json::encode(&Value::Array(vec![
            Value::String(tenant.into()),
            Value::String(workspace.into()),
        ]));
        let hash = crate::hash::sha256(scope.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        Ok(Self {
            tenant,
            workspace,
            url,
            key: format!("git-credentials/{hash}"),
        })
    }
    /// Safe path for operator Vault policies; it contains no token or raw IDs.
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn write(
        &self,
        store: &Store,
        token: Token<'_>,
        expected_version: u64,
        authorize: impl FnOnce() -> bool,
    ) -> Result<Version, Error> {
        let data = self.data(token)?;
        Ok(store.write(&self.key, &data, expected_version, authorize)?)
    }
    fn data(&self, token: Token<'_>) -> Result<Object, Error> {
        if !matches!(token.kind, "pat" | "oauth")
            || token.value.is_empty()
            || token.value.len() > 16384
            || !token.value.bytes().all(|b| (33..=126).contains(&b))
        {
            return Err(Error::Invalid);
        }
        if let Some(expires) = token.expires_at {
            parse_time(expires)?;
        }
        Ok(Object::from([
            ("tenant_id".into(), Value::String(self.tenant.into())),
            ("workspace_id".into(), Value::String(self.workspace.into())),
            ("git_url".into(), Value::String(self.url.into())),
            ("token".into(), Value::String(token.value.into())),
            ("token_type".into(), Value::String(token.kind.into())),
            (
                "expires_at".into(),
                token
                    .expires_at
                    .map_or(Value::Null, |s| Value::String(s.into())),
            ),
        ]))
    }
    /// Resolve metadata once, then read only that immutable version. No legacy
    /// unscoped key fallback, stale-version fallback, or automatic write retry.
    pub fn read(
        &self,
        store: &Store,
        request: &Object,
        now: &Timestamp,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Material>, Error> {
        Remote::parse(self.url)
            .map_err(|_| Error::Invalid)?
            .matches_credential_request(request)
            .map_err(|_| Error::Forbidden)?;
        let Some(version) = store.current(&self.key, &mut authorize)? else {
            return Ok(None);
        };
        let Some(secret) = store.read(&version, &mut authorize)? else {
            return Ok(None);
        };
        let data = secret.data();
        for (key, expected) in [
            ("tenant_id", self.tenant),
            ("workspace_id", self.workspace),
            ("git_url", self.url),
        ] {
            if text(data, key)? != expected {
                return Err(Error::Forbidden);
            }
        }
        let value = text(data, "token")?;
        let kind = text(data, "token_type")?;
        if !matches!(kind, "pat" | "oauth")
            || value.is_empty()
            || value.len() > 16384
            || !value.bytes().all(|b| (33..=126).contains(&b))
        {
            return Err(Error::Invalid);
        }
        let expires = match data.get("expires_at") {
            None | Some(Value::Null) => Value::Null,
            Some(Value::String(s)) => {
                let end = parse_time(s)?;
                if now.elapsed_utc_micros(&end) >= 0 {
                    return Err(Error::Expired);
                }
                Value::String(s.clone())
            }
            _ => return Err(Error::Invalid),
        };
        if !authorize() {
            return Err(Error::Forbidden);
        }
        Ok(Some(Material(Object::from([
            ("username".into(), Value::String("x-access-token".into())),
            ("password".into(), Value::String(value.into())),
            ("token_type".into(), Value::String(kind.into())),
            ("expires_at".into(), expires),
            ("host".into(), request["host"].clone()),
            ("path".into(), request["path"].clone()),
        ]))))
    }
}
fn text<'a>(data: &'a Object, key: &str) -> Result<&'a str, Error> {
    match data.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn parse_time(value: &str) -> Result<Timestamp, Error> {
    Timestamp::from_value(&Value::String(value.into())).map_err(|_| Error::Invalid)
}
