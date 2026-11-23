//! Explicit gateway and template configuration for session worker triggers.
use super::execution_claim::Error;
use crate::{
    http::client::LocalClient,
    json::{Object, Value},
};
use std::time::Duration;
pub struct Config {
    pub kube: LocalClient,
    pub broker: LocalClient,
    pub namespace: String,
    pub configmap: String,
    pub broker_path: String,
    pub source: String,
    pub mount_path: String,
    pub base_path: String,
    pub persistence: Option<Persistence>,
}
pub struct Persistence {
    pub prefix: String,
    pub size: String,
    pub storage_class: Option<String>,
    pub access_modes: Vec<String>,
}
fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}
pub(super) fn client(address: &str, token: &str) -> Result<LocalClient, Error> {
    let addr = std::env::var(address)
        .map_err(|_| Error::Unavailable)?
        .parse()
        .map_err(|_| Error::Invalid)?;
    let mut c = LocalClient::new(addr, Duration::from_secs(10)).map_err(|_| Error::Invalid)?;
    if let Ok(value) = std::env::var(token) {
        c = c.with_bearer(&value).map_err(|_| Error::Invalid)?;
    }
    Ok(c)
}
impl Config {
    pub fn environment() -> Result<Self, Error> {
        if env("KNATIVE_ENABLED", "false") != "true" {
            return Err(Error::Unavailable);
        }
        let persistence = match env("KNATIVE_WORKSPACE_PERSISTENCE_ENABLED", "false").as_str() {
            "false" => None,
            "true" => Some(Persistence {
                prefix: env("KNATIVE_WORKSPACE_PVC_PREFIX", "codetether-workspace"),
                size: env("KNATIVE_WORKSPACE_PERSISTENCE_SIZE", "20Gi"),
                storage_class: std::env::var("KNATIVE_WORKSPACE_PERSISTENCE_STORAGE_CLASS")
                    .ok()
                    .filter(|v| !v.is_empty()),
                access_modes: env(
                    "KNATIVE_WORKSPACE_PERSISTENCE_ACCESS_MODES",
                    "ReadWriteMany",
                )
                .split(',')
                .map(|v| v.trim().into())
                .collect(),
            }),
            _ => return Err(Error::Invalid),
        };
        Ok(Self {
            kube: client(
                "CODETETHER_KNATIVE_KUBE_GATEWAY_ADDR",
                "CODETETHER_KNATIVE_KUBE_GATEWAY_TOKEN",
            )?,
            broker: client(
                "CODETETHER_KNATIVE_GATEWAY_ADDR",
                "CODETETHER_KNATIVE_GATEWAY_TOKEN",
            )?,
            namespace: env("KUBERNETES_NAMESPACE", "a2a-server"),
            configmap: env(
                "KNATIVE_TEMPLATE_CONFIGMAP",
                "codetether-a2a-server-knative-worker-template",
            ),
            broker_path: env("CODETETHER_KNATIVE_BROKER_PATH", "/a2a-server/task-broker"),
            source: env("KNATIVE_CE_SOURCE", "a2a-server"),
            mount_path: env("KNATIVE_WORKSPACE_MOUNT_PATH", "/workspace"),
            base_path: env("KNATIVE_WORKSPACE_BASE_PATH", "/workspace/repos"),
            persistence,
        })
    }
    pub fn volume(&self, workspace: &str) -> Result<Value, Error> {
        let Some(p) = &self.persistence else {
            return Ok(Value::Null);
        };
        // Match existing names when identifiers fit; never silently truncate into
        // another workspace's name. Explicit migration is required for old collisions.
        let name = format!("{}-{workspace}", p.prefix);
        if name.len() > 63 {
            return Err(Error::Invalid);
        }
        Ok(Value::Object(Object::from([
            ("name".into(), Value::String(name)),
            ("size".into(), Value::String(p.size.clone())),
            (
                "storage_class".into(),
                p.storage_class.clone().map_or(Value::Null, Value::String),
            ),
            (
                "access_modes".into(),
                Value::Array(p.access_modes.iter().cloned().map(Value::String).collect()),
            ),
        ])))
    }
    pub fn fingerprint(&self, workspace: &str) -> Result<Object, Error> {
        let mut fields = Object::from([
            (
                "kube_address".into(),
                Value::String(self.kube.address().to_string()),
            ),
            (
                "broker_address".into(),
                Value::String(self.broker.address().to_string()),
            ),
            ("volume".into(), self.volume(workspace)?),
        ]);
        for (key, value) in [
            ("namespace", &self.namespace),
            ("configmap", &self.configmap),
            ("broker_path", &self.broker_path),
            ("source", &self.source),
            ("mount_path", &self.mount_path),
            ("base_path", &self.base_path),
        ] {
            fields.insert(key.into(), Value::String(value.clone()));
        }
        Ok(fields)
    }
}
