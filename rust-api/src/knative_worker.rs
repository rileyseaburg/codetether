//! Owned Knative Serving v1 observations through an explicit local gateway.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
}

pub struct Scope<'a> {
    pub namespace: &'a str,
    pub session: &'a str,
    pub tenant: &'a str,
    pub workspace: &'a str,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Creating,
    Pending,
    Ready,
    Failed,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub uid: String,
    pub resource_version: String,
    pub state: State,
    /// Display only. Never used as an outbound destination by this adapter.
    pub url: Option<String>,
}

/// The caller must bind scope to owned database records and recheck its identity
/// and OPA permissions in `authorize`. A 404 alone means no worker exists.
pub fn lookup(
    client: &LocalClient,
    scope: &Scope<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Option<Observation>, Error> {
    let path = scope.path()?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let response = client.get_json(&path).map_err(|_| Error::Unavailable)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    match response.status {
        404 => Ok(None),
        200 => {
            if response.body.len() > 1024 * 1024 {
                return Err(Error::Unavailable);
            }
            let text = std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?;
            let document = json::parse(text).map_err(|_| Error::Unavailable)?;
            observe(scope, &document).map(Some)
        }
        _ => Err(Error::Unavailable),
    }
}
impl Scope<'_> {
    pub fn service_name(&self) -> Result<String, Error> {
        if !label(self.namespace, 63)
            || !label(self.session, 44)
            || !label_value(self.tenant)
            || !label_value(self.workspace)
        {
            return Err(Error::Invalid);
        }
        Ok(format!("codetether-session-{}", self.session))
    }
    fn path(&self) -> Result<String, Error> {
        Ok(format!(
            "/apis/serving.knative.dev/v1/namespaces/{}/services/{}",
            self.namespace,
            self.service_name()?
        ))
    }
}
fn label(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
}
fn label_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
}
fn object(value: &Value) -> Result<&Object, Error> {
    if let Value::Object(v) = value {
        Ok(v)
    } else {
        Err(Error::Unavailable)
    }
}
fn child<'a>(value: &'a Object, key: &str) -> Result<&'a Object, Error> {
    object(value.get(key).ok_or(Error::Unavailable)?)
}
fn string<'a>(value: &'a Object, key: &str) -> Result<&'a str, Error> {
    match value.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
fn number(value: &Object, key: &str) -> Result<u64, Error> {
    match value.get(key) {
        Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Unavailable),
        _ => Err(Error::Unavailable),
    }
}
fn observe(scope: &Scope<'_>, document: &Value) -> Result<Observation, Error> {
    let name = scope.service_name()?;
    let service = object(document)?;
    if string(service, "apiVersion")? != "serving.knative.dev/v1"
        || string(service, "kind")? != "Service"
    {
        return Err(Error::Unavailable);
    }
    let metadata = child(service, "metadata")?;
    let labels = child(metadata, "labels")?;
    for (fields, key, expected) in [
        (metadata, "name", name.as_str()),
        (metadata, "namespace", scope.namespace),
        (labels, "codetether.run/session", scope.session),
        (labels, "codetether.run/tenant", scope.tenant),
        (labels, "codetether.run/codebase", scope.workspace),
    ] {
        if fields.get(key) != Some(&Value::String(expected.into())) {
            return Err(Error::Forbidden);
        }
    }
    let uid = string(metadata, "uid")?;
    let version = string(metadata, "resourceVersion")?;
    if [uid, version]
        .iter()
        .any(|v| v.is_empty() || v.len() > 1024 || v.chars().any(char::is_control))
    {
        return Err(Error::Unavailable);
    }
    let generation = number(metadata, "generation")?;
    let mut observation = Observation {
        uid: uid.into(),
        resource_version: version.into(),
        state: State::Creating,
        url: None,
    };
    let Some(status) = service.get("status") else {
        return Ok(observation);
    };
    let status = object(status)?;
    if let Some(value) = status.get("url") {
        match value {
            Value::Null => {}
            Value::String(url) if url.len() <= 4096 && !url.chars().any(char::is_control) => {
                observation.url = Some(url.clone())
            }
            _ => return Err(Error::Unavailable),
        }
    }
    // Readiness from an older generation cannot authorize reuse or replacement.
    if !status.contains_key("observedGeneration")
        || number(status, "observedGeneration")? != generation
    {
        observation.state = State::Pending;
        return Ok(observation);
    }
    if let Some(conditions) = status.get("conditions") {
        let Value::Array(conditions) = conditions else {
            return Err(Error::Unavailable);
        };
        if conditions.len() > 64 {
            return Err(Error::Unavailable);
        }
        let mut found = false;
        for condition in conditions {
            let condition = object(condition)?;
            if string(condition, "type")? != "Ready" {
                continue;
            }
            if found {
                return Err(Error::Unavailable);
            }
            found = true;
            observation.state = match string(condition, "status")? {
                "True" => State::Ready,
                "False" => State::Failed,
                "Unknown" => State::Pending,
                _ => return Err(Error::Unavailable),
            };
        }
    }
    Ok(observation)
}

#[cfg(test)]
mod tests;

pub mod template;

pub mod provision;

pub mod volume;

pub mod configmap;

pub mod delete;

pub mod inventory;
