//! Idempotent, owned Service/Trigger creation. The caller owns a durable operation
//! journal and must mark the attempt before entering this module.
use super::{
    Scope, child, object, string,
    template::{Rendered, validate_rendered},
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Unavailable,
    OutcomeUnknown,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub service_uid: String,
    pub trigger_uid: String,
}
const OPERATION: &str = "codetether.run/provisioning-id";

/// Stable worker ownership across multiple task operations in the same session.
pub fn session_operation(scope: &Scope<'_>) -> Result<String, Error> {
    scope.service_name().map_err(|_| Error::Invalid)?;
    let identity = Value::Array(
        [
            scope.namespace,
            scope.tenant,
            scope.workspace,
            scope.session,
        ]
        .into_iter()
        .map(|v| Value::String(v.into()))
        .collect(),
    );
    let digest = crate::hash::sha256(json::encode(&identity).as_bytes());
    let mut result = String::from("session-");
    for byte in digest {
        use std::fmt::Write;
        write!(&mut result, "{byte:02x}").expect("write to string");
    }
    Ok(result)
}

/// No rollback deletion, retries, or replacement of a failed Service. A partial
/// success stays available for reconciliation using the same operation ID.
pub fn ensure(
    client: &LocalClient,
    scope: &Scope<'_>,
    rendered: &Rendered,
    operation: &str,
    mut authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    validate_rendered(rendered, scope).map_err(|_| Error::Invalid)?;
    if operation.is_empty()
        || operation.len() > 128
        || !operation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let service = owned(&rendered.service, operation)?;
    let trigger = owned(&rendered.trigger, operation)?;
    let service_collection = format!(
        "/apis/serving.knative.dev/v1/namespaces/{}/services",
        scope.namespace
    );
    let trigger_collection = format!(
        "/apis/eventing.knative.dev/v1/namespaces/{}/triggers",
        scope.namespace
    );
    let service_uid = ensure_one(client, &service_collection, &service, &mut authorize)?;
    let trigger_uid = ensure_one(client, &trigger_collection, &trigger, &mut authorize)
        .map_err(|_| Error::OutcomeUnknown)?;
    Ok(Receipt {
        service_uid,
        trigger_uid,
    })
}
fn owned(value: &Value, operation: &str) -> Result<Value, Error> {
    let mut root = object(value).map_err(|_| Error::Invalid)?.clone();
    let mut meta = child(&root, "metadata")
        .map_err(|_| Error::Invalid)?
        .clone();
    if [
        "uid",
        "resourceVersion",
        "deletionTimestamp",
        "generateName",
        "ownerReferences",
    ]
    .iter()
    .any(|key| meta.contains_key(*key))
        || root.contains_key("status")
    {
        return Err(Error::Invalid);
    }
    let mut annotations = match meta.get("annotations") {
        None => Object::new(),
        Some(Value::Object(v)) => v.clone(),
        _ => return Err(Error::Invalid),
    };
    if annotations
        .get(OPERATION)
        .is_some_and(|v| v != &Value::String(operation.into()))
    {
        return Err(Error::Conflict);
    }
    annotations.insert(OPERATION.into(), Value::String(operation.into()));
    meta.insert("annotations".into(), Value::Object(annotations));
    root.insert("metadata".into(), Value::Object(meta));
    Ok(Value::Object(root))
}
fn parse(bytes: &[u8]) -> Result<Value, Error> {
    if bytes.len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)
}
fn check(auth: &mut impl FnMut() -> bool) -> Result<(), Error> {
    if auth() {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}
pub(super) fn ensure_one(
    client: &LocalClient,
    collection: &str,
    desired: &Value,
    authorize: &mut impl FnMut() -> bool,
) -> Result<String, Error> {
    let root = object(desired).map_err(|_| Error::Invalid)?;
    let name = string(child(root, "metadata").map_err(|_| Error::Invalid)?, "name")
        .map_err(|_| Error::Invalid)?;
    let path = format!("{collection}/{name}");
    check(authorize)?;
    let response = client.get_json(&path).map_err(|_| Error::Unavailable)?;
    check(authorize)?;
    let prior = parse(&response.body)?;
    if response.status == 200 {
        return verify(&prior, desired);
    }
    if response.status != 404
        || !not_found(&prior, name, collection.rsplit('/').next().unwrap_or(""))
    {
        return Err(Error::Unavailable);
    }
    check(authorize)?;
    let body = json::encode(desired);
    if body.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let response = client
        .post_json(collection, body.as_bytes())
        .map_err(|_| Error::OutcomeUnknown)?;
    // A conflict may be a concurrent creation by the same operation. Read back
    // ownership and desired fields; never adopt by name alone.
    if !matches!(response.status, 200 | 201 | 409) {
        return Err(Error::OutcomeUnknown);
    }
    check(authorize).map_err(|_| Error::OutcomeUnknown)?;
    let response = client.get_json(&path).map_err(|_| Error::OutcomeUnknown)?;
    if response.status != 200 {
        return Err(Error::OutcomeUnknown);
    }
    check(authorize).map_err(|_| Error::OutcomeUnknown)?;
    let current = parse(&response.body).map_err(|_| Error::OutcomeUnknown)?;
    verify(&current, desired).map_err(|_| Error::OutcomeUnknown)
}
fn not_found(value: &Value, name: &str, kind: &str) -> bool {
    let Ok(root) = object(value) else {
        return false;
    };
    let Ok(details) = child(root, "details") else {
        return false;
    };
    string(root, "kind") == Ok("Status")
        && string(root, "reason") == Ok("NotFound")
        && string(details, "name") == Ok(name)
        && string(details, "kind") == Ok(kind)
}
fn verify(actual: &Value, desired: &Value) -> Result<String, Error> {
    let root = object(actual).map_err(|_| Error::Conflict)?;
    let meta = child(root, "metadata").map_err(|_| Error::Conflict)?;
    if !matches!(meta.get("deletionTimestamp"), None | Some(Value::Null))
        || !contains(actual, desired)
    {
        return Err(Error::Conflict);
    }
    let uid = string(meta, "uid").map_err(|_| Error::Conflict)?;
    let version = string(meta, "resourceVersion").map_err(|_| Error::Conflict)?;
    if [uid, version]
        .iter()
        .any(|v| v.is_empty() || v.len() > 1024 || v.chars().any(char::is_control))
    {
        return Err(Error::Conflict);
    }
    Ok(uid.into())
}
// Kubernetes adds default object fields. Desired arrays retain exact order and
// length so extra containers, environment entries, or volume mounts conflict.
fn contains(actual: &Value, desired: &Value) -> bool {
    match (actual, desired) {
        (Value::Object(a), Value::Object(d)) => d
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|a| contains(a, v))),
        (Value::Array(a), Value::Array(d)) => {
            a.len() == d.len() && a.iter().zip(d).all(|(a, d)| contains(a, d))
        }
        _ => actual == desired,
    }
}
#[cfg(test)]
mod tests;
