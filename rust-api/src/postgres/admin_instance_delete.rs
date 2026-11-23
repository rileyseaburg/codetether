//! UID-preconditioned namespace deletion; no forced finalization or retries.
use super::{admin_directory::authorize, execution_claim::Error, loop_http::Services};
use crate::{
    http::client::{ClientResponse, LocalClient},
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
};
fn object(response: &ClientResponse) -> Result<Object, Error> {
    if response.body.len() > 1024 * 1024 {
        return Err(Error::OutcomeUnknown);
    }
    match json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::OutcomeUnknown)?)
        .map_err(|_| Error::OutcomeUnknown)?
    {
        Value::Object(o) => Ok(o),
        _ => Err(Error::OutcomeUnknown),
    }
}
fn string<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn child<'a>(o: &'a Object, key: &str) -> Option<&'a Object> {
    match o.get(key) {
        Some(Value::Object(s)) => Some(s),
        _ => None,
    }
}
fn absent(response: &ClientResponse, namespace: &str) -> bool {
    if response.status != 404 {
        return false;
    }
    let Ok(o) = object(response) else {
        return false;
    };
    string(&o, "kind") == Some("Status")
        && string(&o, "reason") == Some("NotFound")
        && child(&o, "details").is_some_and(|d| {
            string(d, "name") == Some(namespace) && string(d, "kind") == Some("namespaces")
        })
}
pub(super) fn execute(
    identity: &impl IdentityVerifier,
    services: &Services<'_>,
    client: &LocalClient,
    id: &str,
    namespace: &str,
) -> Result<(), Error> {
    authorize(identity, services)?;
    let path = format!("/api/v1/namespaces/{namespace}");
    let found = client.get_json(&path).map_err(|_| Error::OutcomeUnknown)?;
    if absent(&found, namespace) {
        return Ok(());
    }
    if found.status != 200 {
        return Err(Error::OutcomeUnknown);
    }
    let found = object(&found)?;
    let metadata = child(&found, "metadata").ok_or(Error::OutcomeUnknown)?;
    if string(&found, "kind") != Some("Namespace") || string(metadata, "name") != Some(namespace) {
        return Err(Error::OutcomeUnknown);
    }
    let uid = string(metadata, "uid")
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or(Error::OutcomeUnknown)?;
    // The caller holds the tenant row lock, but the operation identity must commit
    // independently before sending a potentially irreversible external request.
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    let result=c.query("UPDATE admin_instance_operations SET namespace_uid=$2,updated_at=NOW() WHERE id=$1 AND status='running' AND namespace_uid IS NULL",&[Some(id),Some(uid)]).map_err(|_|Error::Unavailable)?;
    if result.command != "UPDATE 1" {
        return Err(Error::Conflict);
    }
    authorize(identity, services)?;
    let body = Value::Object(Object::from([
        ("apiVersion".into(), Value::String("v1".into())),
        ("kind".into(), Value::String("DeleteOptions".into())),
        (
            "propagationPolicy".into(),
            Value::String("Foreground".into()),
        ),
        (
            "preconditions".into(),
            Value::Object(Object::from([("uid".into(), Value::String(uid.into()))])),
        ),
    ]));
    let response = client
        .delete_json(&path, json::encode(&body).as_bytes())
        .map_err(|_| Error::OutcomeUnknown)?;
    if absent(&response, namespace) {
        return Ok(());
    }
    if !matches!(response.status, 200 | 202) {
        return Err(Error::OutcomeUnknown);
    }
    let value = object(&response)?;
    let accepted = if string(&value, "kind") == Some("Namespace") {
        child(&value, "metadata").is_some_and(|m| {
            string(m, "name") == Some(namespace)
                && string(m, "uid") == Some(uid)
                && string(m, "deletionTimestamp").is_some_and(|s| !s.is_empty())
        })
    } else {
        string(&value, "kind") == Some("Status")
            && string(&value, "status") == Some("Success")
            && child(&value, "details").is_some_and(|d| {
                string(d, "name") == Some(namespace) && string(d, "uid") == Some(uid)
            })
    };
    if accepted {
        Ok(())
    } else {
        Err(Error::OutcomeUnknown)
    }
}
