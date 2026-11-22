//! Legacy Redis agent registry storage. Callers own card/schema validation and
//! authorization; a registry record is not proof of workload identity.
use crate::{
    json::{self, Object, Value},
    redis::{Client, Reply},
    timestamp::Timestamp,
};
use std::collections::BTreeMap;
mod discovery;
pub use discovery::{DiscoverySnapshot, StaleRecord};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Redis(crate::redis::Error),
    InvalidRecord,
}
impl From<crate::redis::Error> for Error {
    fn from(value: crate::redis::Error) -> Self {
        Self::Redis(value)
    }
}
pub struct Registry {
    client: Client,
}
/// Opaque stored fields preserve extensions from older and newer servers.
pub struct Record {
    pub fields: BTreeMap<String, String>,
}
impl Registry {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
    /// Store an already schema-validated card without dropping its extensions.
    /// Omitted routing fields retain their previous values, matching Python HSET.
    pub fn register(
        &self,
        card: &Value,
        role: Option<&str>,
        instance: Option<&str>,
        models: &[String],
        now: &Timestamp,
    ) -> Result<(), Error> {
        let Value::Object(object) = card else {
            return Err(Error::InvalidRecord);
        };
        let Some(Value::String(name)) = object.get("name") else {
            return Err(Error::InvalidRecord);
        };
        valid_name(name)?;
        let (role, instance) = match (role.filter(|s| !s.is_empty()), name.split_once(':')) {
            (None, Some((role, instance))) => (Some(role), Some(instance)),
            (role, _) => (role, instance),
        };
        let mut fields = vec![
            ("card", json::encode(card)),
            ("last_seen", now.isoformat()),
            ("status", "active".into()),
        ];
        if let Some(role) = role.filter(|s| !s.is_empty()) {
            valid_segment(role)?;
            fields.push(("role", role.into()));
        }
        if let Some(instance) = instance.filter(|s| !s.is_empty()) {
            valid_segment(instance)?;
            fields.push(("instance_id", instance.into()));
        }
        if !models.is_empty() {
            fields.push((
                "models_supported",
                json::encode(&Value::Array(
                    models.iter().cloned().map(Value::String).collect(),
                )),
            ));
        }
        if fields.iter().any(|(_, value)| value.len() > 1024 * 1024) {
            return Err(Error::InvalidRecord);
        }
        self.mutate("register", name, &fields, now).map(|_| ())
    }
    /// Mark inactive, retaining the card for direct lookup and diagnostics.
    pub fn unregister(&self, name: &str, now: &Timestamp) -> Result<(), Error> {
        self.mutate("unregister", name, &[], now).map(|_| ())
    }
    /// Refresh only an existing hash; this does not reactivate an inactive agent.
    pub fn heartbeat(&self, name: &str, now: &Timestamp) -> Result<bool, Error> {
        self.mutate("heartbeat", name, &[], now)
    }
    pub fn get(&self, name: &str) -> Result<Option<Record>, Error> {
        valid_name(name)?;
        let Reply::Array(Some(parts)) = self
            .client
            .command(&[b"HGETALL", format!("agents:{name}").as_bytes()])?
        else {
            return Err(Error::InvalidRecord);
        };
        if parts.is_empty() {
            return Ok(None);
        }
        if parts.len() % 2 != 0 {
            return Err(Error::InvalidRecord);
        }
        let mut fields = BTreeMap::new();
        let mut parts = parts.into_iter();
        while let Some(key) = parts.next() {
            fields.insert(text(key)?, text(parts.next().ok_or(Error::InvalidRecord)?)?);
        }
        Ok(Some(Record { fields }))
    }
    /// Raw index candidates. Discovery must still apply liveness/card checks.
    pub fn candidates(&self, role: Option<&str>) -> Result<Vec<String>, Error> {
        let key = if let Some(role) = role {
            valid_segment(role)?;
            format!("agents:role:{role}")
        } else {
            "agents:registry".into()
        };
        let Reply::Array(Some(parts)) = self.client.command(&[b"SMEMBERS", key.as_bytes()])? else {
            return Err(Error::InvalidRecord);
        };
        let mut names = parts.into_iter().map(text).collect::<Result<Vec<_>, _>>()?;
        names.sort();
        Ok(names)
    }
    fn mutate(
        &self,
        mode: &str,
        name: &str,
        fields: &[(&str, String)],
        now: &Timestamp,
    ) -> Result<bool, Error> {
        valid_name(name)?;
        let kind = if mode == "register" {
            "agent.registered"
        } else {
            "agent.unregistered"
        };
        let payload = json::encode(&Value::Object(Object::from([
            ("type".into(), Value::String(kind.into())),
            (
                "data".into(),
                Value::Object(Object::from([
                    ("agent_name".into(), Value::String(name.into())),
                    ("timestamp".into(), Value::String(now.isoformat())),
                ])),
            ),
            ("timestamp".into(), Value::String(now.isoformat())),
        ])));
        let mut args = vec![
            "EVAL".into(),
            include_str!("mutate.lua").into(),
            "2".into(),
            format!("agents:{name}"),
            "agents:registry".into(),
            mode.into(),
            name.into(),
            now.isoformat(),
            kind.into(),
            payload,
        ];
        for (key, value) in fields {
            args.extend([(*key).into(), value.clone()]);
        }
        match self
            .client
            .command(&args.iter().map(|s| s.as_bytes()).collect::<Vec<_>>())?
        {
            Reply::Integer(value @ (0 | 1)) => Ok(value == 1),
            _ => Err(Error::InvalidRecord),
        }
    }
}
fn text(value: Reply) -> Result<String, Error> {
    let Reply::Bulk(Some(bytes)) = value else {
        return Err(Error::InvalidRecord);
    };
    String::from_utf8(bytes).map_err(|_| Error::InvalidRecord)
}
fn valid_segment(value: &str) -> Result<(), Error> {
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        Err(Error::InvalidRecord)
    } else {
        Ok(())
    }
}
fn valid_name(name: &str) -> Result<(), Error> {
    valid_segment(name)?;
    // Prevent agent hashes colliding with registry/role index namespaces.
    if name == "registry" || name.starts_with("role:") {
        Err(Error::InvalidRecord)
    } else {
        Ok(())
    }
}
