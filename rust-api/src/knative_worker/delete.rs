//! Guarded deletion of a journal-pinned worker resource. Never deletes a PVC.
//! The caller must persist resource UIDs and its attempt before calling this.
use super::{Scope, child, object, string};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
#[derive(Clone, Copy)]
pub enum Resource {
    Service,
    Trigger,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Unavailable,
    OutcomeUnknown,
}
#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Absent,
    Pending,
}
impl Resource {
    fn identity(self, scope: &Scope<'_>) -> Result<(String, String, String, &'static str), Error> {
        let service = scope.service_name().map_err(|_| Error::Invalid)?;
        let (group, collection, name, kind) = match self {
            Self::Service => ("serving.knative.dev", "services", service, "Service"),
            Self::Trigger => (
                "eventing.knative.dev",
                "triggers",
                format!("trigger-session-{}", scope.session),
                "Trigger",
            ),
        };
        Ok((
            format!(
                "/apis/{group}/v1/namespaces/{}/{collection}/{name}",
                scope.namespace
            ),
            format!("{group}/v1"),
            name,
            kind,
        ))
    }
}
fn text_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}
#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub uid: String,
    pub resource_version: String,
    pub deleting: bool,
}
/// Discover an owned resource identity without modifying it.
pub fn discover(
    client: &LocalClient,
    scope: &Scope<'_>,
    resource: Resource,
    mut authorize: impl FnMut() -> bool,
) -> Result<Option<Identity>, Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let result = read(client, scope, resource, None)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    Ok(result)
}
fn read(
    client: &LocalClient,
    scope: &Scope<'_>,
    resource: Resource,
    expected_uid: Option<&str>,
) -> Result<Option<Identity>, Error> {
    let (path, version, name, kind) = resource.identity(scope)?;
    let response = client.get_json(&path).map_err(|_| Error::Unavailable)?;
    if response.body.len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    let value = json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)?;
    let root = object(&value).map_err(|_| Error::Unavailable)?;
    let get = |key| string(root, key).map_err(|_| Error::Unavailable);
    if response.status == 404 {
        let details = child(root, "details").map_err(|_| Error::Unavailable)?;
        if get("kind")? == "Status"
            && get("reason")? == "NotFound"
            && string(details, "name").ok() == Some(name.as_str())
        {
            return Ok(None);
        }
        return Err(Error::Unavailable);
    }
    if response.status != 200 {
        return Err(Error::Unavailable);
    }
    if get("apiVersion")? != version || get("kind")? != kind {
        return Err(Error::Unavailable);
    }
    let metadata = child(root, "metadata").map_err(|_| Error::Unavailable)?;
    let labels = child(metadata, "labels").map_err(|_| Error::Unavailable)?;
    for (fields, key, expected) in [
        (metadata, "name", name.as_str()),
        (metadata, "namespace", scope.namespace),
        (labels, "codetether.run/session", scope.session),
        (labels, "codetether.run/tenant", scope.tenant),
        (labels, "codetether.run/codebase", scope.workspace),
    ] {
        if string(fields, key).ok() != Some(expected) {
            return Err(Error::Forbidden);
        }
    }
    let uid = string(metadata, "uid").map_err(|_| Error::Unavailable)?;
    if !text_ok(uid) {
        return Err(Error::Unavailable);
    }
    if expected_uid.is_some_and(|expected| uid != expected) {
        return Err(Error::Conflict);
    }
    let rv = string(metadata, "resourceVersion").map_err(|_| Error::Unavailable)?;
    if !text_ok(rv) {
        return Err(Error::Unavailable);
    }
    let deleting = match metadata.get("deletionTimestamp") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if text_ok(s) => true,
        _ => return Err(Error::Unavailable),
    };
    Ok(Some(Identity {
        uid: uid.into(),
        resource_version: rv.into(),
        deleting,
    }))
}
/// Authorization must recheck tenant ownership, inactivity, and outstanding work.
/// Accepted deletion is not completion; finalizers can keep the resource present.
/// Run for the Trigger first and wait for Absent before deleting the Service.
pub fn remove(
    client: &LocalClient,
    scope: &Scope<'_>,
    resource: Resource,
    expected_uid: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<State, Error> {
    if !text_ok(expected_uid) {
        return Err(Error::Invalid);
    }
    let (path, _, _, _) = resource.identity(scope)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let observed = read(client, scope, resource, Some(expected_uid))?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let Some(identity) = observed else {
        return Ok(State::Absent);
    };
    if identity.deleting {
        return Ok(State::Pending);
    }
    let body = Value::Object(Object::from([
        ("apiVersion".into(), Value::String("v1".into())),
        ("kind".into(), Value::String("DeleteOptions".into())),
        (
            "propagationPolicy".into(),
            Value::String("Foreground".into()),
        ),
        (
            "preconditions".into(),
            Value::Object(Object::from([
                ("uid".into(), Value::String(expected_uid.into())),
                (
                    "resourceVersion".into(),
                    Value::String(identity.resource_version),
                ),
            ])),
        ),
    ]));
    let response = client
        .delete_json(&path, json::encode(&body).as_bytes())
        .map_err(|_| Error::OutcomeUnknown)?;
    match response.status {
        200 | 202 | 404 => {}
        409 => return Err(Error::Conflict),
        _ => return Err(Error::OutcomeUnknown),
    }
    if !authorize() {
        return Err(Error::OutcomeUnknown);
    }
    let observed =
        read(client, scope, resource, Some(expected_uid)).map_err(|_| Error::OutcomeUnknown)?;
    if !authorize() {
        return Err(Error::OutcomeUnknown);
    }
    Ok(if observed.is_none() {
        State::Absent
    } else {
        State::Pending
    })
}
/// Read-only recovery for an interrupted deletion. Presence never triggers a retry.
pub fn inspect(
    client: &LocalClient,
    scope: &Scope<'_>,
    resource: Resource,
    expected_uid: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<State, Error> {
    if !text_ok(expected_uid) {
        return Err(Error::Invalid);
    }
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let found = read(client, scope, resource, Some(expected_uid))?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    Ok(if found.is_none() {
        State::Absent
    } else {
        State::Pending
    })
}
#[cfg(test)]
mod tests;
