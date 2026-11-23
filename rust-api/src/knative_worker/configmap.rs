//! Atomic JSON-template snapshots from trusted Kubernetes ConfigMaps.
use super::{
    Error, Scope, child, label, object, string,
    template::{self, Rendered, Workspace},
};
use crate::{
    http::client::LocalClient,
    json::{self, Value},
};

/// Contains deployment configuration; deliberately does not implement Debug.
pub struct Snapshot {
    namespace: String,
    pub name: String,
    pub uid: String,
    pub resource_version: String,
    service: String,
    trigger: String,
}
impl Snapshot {
    /// Rendering is bound to the namespace from which this snapshot was loaded.
    pub fn render(&self, scope: &Scope<'_>, workspace: &Workspace<'_>) -> Result<Rendered, Error> {
        if scope.namespace != self.namespace {
            return Err(Error::Forbidden);
        }
        template::render(&self.service, &self.trigger, scope, workspace)
    }
}
/// Caller chooses the ConfigMap from trusted deployment settings and checks its
/// identity/OPA access in the callback. No ambient kubeconfig, YAML fallback,
/// retries, or cached snapshot is used when the read fails.
pub fn load(
    client: &LocalClient,
    namespace: &str,
    name: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<Snapshot, Error> {
    if !label(namespace, 63) || name.len() > 253 || name.split('.').any(|part| !label(part, 63)) {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let response = client
        .get_json(&format!("/api/v1/namespaces/{namespace}/configmaps/{name}"))
        .map_err(|_| Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if response.status != 200 || response.body.len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    let value = json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)?;
    inspect(namespace, name, &value)
}
fn inspect(namespace: &str, name: &str, value: &Value) -> Result<Snapshot, Error> {
    let root = object(value)?;
    if string(root, "apiVersion")? != "v1" || string(root, "kind")? != "ConfigMap" {
        return Err(Error::Unavailable);
    }
    let metadata = child(root, "metadata")?;
    if string(metadata, "name")? != name
        || string(metadata, "namespace")? != namespace
        || !matches!(metadata.get("deletionTimestamp"), None | Some(Value::Null))
    {
        return Err(Error::Forbidden);
    }
    let uid = string(metadata, "uid")?;
    let version = string(metadata, "resourceVersion")?;
    if [uid, version]
        .iter()
        .any(|s| s.is_empty() || s.len() > 1024 || s.chars().any(char::is_control))
    {
        return Err(Error::Unavailable);
    }
    let data = child(root, "data")?;
    let service = string(data, "service-template.json")?;
    let trigger = string(data, "trigger-template.json")?;
    for text in [service, trigger] {
        if text.len() > 512 * 1024 || !matches!(json::parse(text), Ok(Value::Object(_))) {
            return Err(Error::Invalid);
        }
    }
    Ok(Snapshot {
        namespace: namespace.into(),
        name: name.into(),
        uid: uid.into(),
        resource_version: version.into(),
        service: service.into(),
        trigger: trigger.into(),
    })
}
#[cfg(test)]
mod tests;
