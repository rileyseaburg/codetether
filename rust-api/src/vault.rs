//! Version-pinned Vault KV v2 secrets through a configured local TLS gateway.
//! No ambient token lookup, transparent retry, or fallback to the latest value.
use crate::{
    http::client::{ClientResponse, LocalClient},
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Rejected(u16),
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    mount: String,
    path: String,
    number: u64,
}
impl Version {
    pub fn number(&self) -> u64 {
        self.number
    }
    /// The exact versioned Vault read path; contains no secret material.
    pub fn reference(&self) -> String {
        format!(
            "/v1/{}/data/{}?version={}",
            self.mount, self.path, self.number
        )
    }
}
/// Neither credential containers nor secret data implement Debug/serialization.
pub struct Store {
    client: LocalClient,
    token: String,
    mount: String,
}
pub struct Secret {
    data: Object,
}
impl Secret {
    pub fn data(&self) -> &Object {
        &self.data
    }
}
fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn path(s: &str) -> bool {
    !s.is_empty() && s.len() <= 160 && s.split('/').all(segment)
}
fn object(value: &Value) -> Result<&Object, Error> {
    match value {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Unknown),
    }
}
fn number(value: Option<&Value>) -> Result<u64, Error> {
    match value {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Unknown),
        _ => Err(Error::Unknown),
    }
}
fn body(response: ClientResponse) -> Result<Value, Error> {
    if response.status != 200 {
        return Err(if (400..500).contains(&response.status) {
            Error::Rejected(response.status)
        } else {
            Error::Unknown
        });
    }
    json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unknown)?)
        .map_err(|_| Error::Unknown)
}
impl Store {
    pub fn new(client: LocalClient, token: String, mount: String) -> Result<Self, Error> {
        if token.is_empty()
            || token.len() > 4096
            || !token.bytes().all(|b| (33..=126).contains(&b))
            || mount.len() > 32
            || !segment(&mount)
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            client,
            token,
            mount,
        })
    }
    /// Probe service health and token validity without returning token metadata.
    /// This does not establish permission to read any user's secret path.
    pub fn status(&self, mut authorize: impl FnMut() -> bool) -> Result<Object, Error> {
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let health = self
            .client
            .get_json("/v1/sys/health")
            .map_err(|_| Error::Unknown)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if !matches!(health.status, 200 | 429 | 472 | 473 | 474 | 501 | 503 | 530) {
            return Err(Error::Unknown);
        }
        let value = json::parse(std::str::from_utf8(&health.body).map_err(|_| Error::Unknown)?)
            .map_err(|_| Error::Unknown)?;
        let health_body = object(&value)?;
        let boolean = |key| match health_body.get(key) {
            Some(Value::Bool(v)) => Ok(*v),
            _ => Err(Error::Unknown),
        };
        let initialized = boolean("initialized")?;
        let sealed = boolean("sealed")?;
        let lookup = self
            .client
            .vault_json("GET", "/v1/auth/token/lookup-self", &[], &self.token)
            .map_err(|_| Error::Unknown)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let authenticated = match lookup.status {
            200 => {
                let value = body(lookup)?;
                let data = object(object(&value)?.get("data").ok_or(Error::Unknown)?)?;
                if data.get("id") != Some(&Value::String(self.token.clone())) {
                    return Err(Error::Unknown);
                }
                true
            }
            401 | 403 => false,
            _ => return Err(Error::Unknown),
        };
        Ok(Object::from([
            ("connected".into(), Value::Bool(true)),
            ("initialized".into(), Value::Bool(initialized)),
            ("sealed".into(), Value::Bool(sealed)),
            (
                "healthy".into(),
                Value::Bool(initialized && !sealed && matches!(health.status, 200 | 429 | 473)),
            ),
            (
                "health_status".into(),
                Value::from(u64::from(health.status)),
            ),
            ("authenticated".into(), Value::Bool(authenticated)),
            ("authorization_checked".into(), Value::Bool(false)),
        ]))
    }
    /// List immediate leaf keys only. Directory entries are validated but not
    /// traversed. A missing directory is empty; authorization errors are not.
    pub fn list(
        &self,
        directory: &str,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Vec<String>, Error> {
        if !path(directory) {
            return Err(Error::Invalid);
        }
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = self
            .client
            .vault_json(
                "GET",
                &format!("/v1/{}/metadata/{directory}?list=true", self.mount),
                &[],
                &self.token,
            )
            .map_err(|_| Error::Unknown)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if response.status == 404 {
            return Ok(Vec::new());
        }
        let value = body(response)?;
        let data = object(object(&value)?.get("data").ok_or(Error::Unknown)?)?;
        let Some(Value::Array(keys)) = data.get("keys") else {
            return Err(Error::Unknown);
        };
        if keys.len() > 1024 {
            return Err(Error::Unknown);
        }
        let mut found = std::collections::BTreeSet::new();
        for key in keys {
            let Value::String(key) = key else {
                return Err(Error::Unknown);
            };
            let leaf = key.strip_suffix('/').unwrap_or(key);
            if !segment(leaf) || !path(&format!("{directory}/{leaf}")) {
                return Err(Error::Unknown);
            }
            if !key.ends_with('/') {
                found.insert(key.clone());
            }
        }
        Ok(found.into_iter().collect())
    }
    /// Resolve the current version once. Even a soft-deleted latest version is
    /// returned, allowing CAS updates without guessing zero or reviving old data.
    /// Secret reads still use `read` with this exact immutable version.
    pub fn current(
        &self,
        key: &str,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Version>, Error> {
        if !path(key) {
            return Err(Error::Invalid);
        }
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = self
            .client
            .vault_json(
                "GET",
                &format!("/v1/{}/metadata/{key}", self.mount),
                &[],
                &self.token,
            )
            .map_err(|_| Error::Unknown)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if response.status == 404 {
            return Ok(None);
        }
        let value = body(response)?;
        let data = object(object(&value)?.get("data").ok_or(Error::Unknown)?)?;
        let number = number(data.get("current_version"))?;
        self.version(key, number)
            .map(Some)
            .map_err(|_| Error::Unknown)
    }
    pub fn version(&self, key: &str, number: u64) -> Result<Version, Error> {
        if !path(key) || number == 0 || number > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        Ok(Version {
            mount: self.mount.clone(),
            path: key.into(),
            number,
        })
    }
    pub fn resolve(&self, reference: &str) -> Result<Version, Error> {
        let prefix = format!("/v1/{}/data/", self.mount);
        let (path, version) = reference
            .strip_prefix(&prefix)
            .and_then(|s| s.split_once("?version="))
            .ok_or(Error::Invalid)?;
        let version = self.version(path, version.parse().map_err(|_| Error::Invalid)?)?;
        if version.reference() != reference {
            return Err(Error::Invalid);
        }
        Ok(version)
    }
    /// CAS 0 creates only when the key does not exist. Higher values require
    /// that exact current version; a failure never falls back to blind writes.
    pub fn write(
        &self,
        key: &str,
        data: &Object,
        current_version: u64,
        authorize: impl FnOnce() -> bool,
    ) -> Result<Version, Error> {
        let next = self.version(key, current_version.checked_add(1).ok_or(Error::Invalid)?)?;
        if data.is_empty()
            || data.len() > 64
            || data
                .iter()
                .any(|(k, _)| k.is_empty() || k.len() > 255 || k.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
        let data = Value::Object(data.clone());
        if json::encode(&data).len() > 65536 {
            return Err(Error::Invalid);
        }
        let payload = json::encode(&Value::Object(Object::from([
            ("data".into(), data),
            (
                "options".into(),
                Value::Object(Object::from([("cas".into(), current_version.into())])),
            ),
        ])));
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let value = body(
            self.client
                .vault_json(
                    "POST",
                    &format!("/v1/{}/data/{key}", self.mount),
                    payload.as_bytes(),
                    &self.token,
                )
                .map_err(|_| Error::Unknown)?,
        )?;
        let receipt = object(object(&value)?.get("data").ok_or(Error::Unknown)?)?;
        if number(receipt.get("version"))? != next.number {
            return Err(Error::Unknown);
        }
        Ok(next)
    }
    /// Missing/deleted versions never resolve to another version. Permissions
    /// are checked before reading and before exposing the returned secret.
    pub fn read(
        &self,
        version: &Version,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Secret>, Error> {
        if version.mount != self.mount {
            return Err(Error::Invalid);
        }
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = self
            .client
            .vault_json("GET", &version.reference(), &[], &self.token)
            .map_err(|_| Error::Unknown)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if response.status == 404 {
            return Ok(None);
        }
        let value = body(response)?;
        let data = object(object(&value)?.get("data").ok_or(Error::Unknown)?)?;
        let metadata = object(data.get("metadata").ok_or(Error::Unknown)?)?;
        if number(metadata.get("version"))? != version.number {
            return Err(Error::Unknown);
        }
        match (metadata.get("destroyed"), metadata.get("deletion_time")) {
            (Some(Value::Bool(true)), _) => return Ok(None),
            (Some(Value::Bool(false)), Some(Value::String(s))) if !s.is_empty() => return Ok(None),
            (Some(Value::Bool(false)), Some(Value::String(s))) if s.is_empty() => (),
            _ => return Err(Error::Unknown),
        }
        let data = object(data.get("data").ok_or(Error::Unknown)?)?;
        if json::encode(&Value::Object(data.clone())).len() > 65536 {
            return Err(Error::Unknown);
        }
        Ok(Some(Secret { data: data.clone() }))
    }
    /// Soft-delete only the requested version, preserving newer values. This
    /// does not destroy history or delete a whole key's metadata.
    pub fn delete(&self, version: &Version, authorize: impl FnOnce() -> bool) -> Result<(), Error> {
        if version.mount != self.mount {
            return Err(Error::Invalid);
        }
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let payload = json::encode(&Value::Object(Object::from([(
            "versions".into(),
            Value::Array(vec![version.number.into()]),
        )])));
        let response = self
            .client
            .vault_json(
                "POST",
                &format!("/v1/{}/delete/{}", self.mount, version.path),
                payload.as_bytes(),
                &self.token,
            )
            .map_err(|_| Error::Unknown)?;
        match response.status {
            204 => Ok(()),
            400..500 => Err(Error::Rejected(response.status)),
            _ => Err(Error::Unknown),
        }
    }
}
