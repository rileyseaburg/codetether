//! Single-attempt writes and read-only reconciliation. The caller must durably
//! journal each resource before creation and retain its Prepared intent on retry.
pub mod readiness;
use super::{Config, Scope, Tier};
use crate::{
    http::client::LocalClient,
    json::{self, Value},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Unavailable,
    OutcomeUnknown,
}
pub struct Prepared {
    collection: String,
    path: String,
    body: Value,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub uid: String,
    pub resource_version: String,
}

/// Generate immutable, operation-bound intents; callers cannot redirect writes
/// to arbitrary Kubernetes collections by mutating rendered resources.
pub fn prepare(
    scope: Scope<'_>,
    config: Config<'_>,
    tier: Tier,
    operation: &str,
) -> Result<Vec<Prepared>, Error> {
    validate_operation(operation)?;
    let rendered = super::render(scope, config, tier).map_err(|_| Error::Invalid)?;
    rendered
        .resources
        .into_iter()
        .map(|r| bind(r, operation))
        .collect()
}
fn validate_operation(operation: &str) -> Result<(), Error> {
    if operation.is_empty()
        || operation.len() > 128
        || !operation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
fn bind(r: super::Resource, operation: &str) -> Result<Prepared, Error> {
    let Value::Object(mut root) = r.body else {
        return Err(Error::Invalid);
    };
    let Some(Value::Object(mut meta)) = root.get("metadata").cloned() else {
        return Err(Error::Invalid);
    };
    let Some(Value::String(name)) = meta.get("name") else {
        return Err(Error::Invalid);
    };
    let path = format!("{}/{}", r.collection, name);
    let Some(Value::Object(mut annotations)) = meta.get("annotations").cloned() else {
        return Err(Error::Invalid);
    };
    annotations.insert(
        "codetether.run/provisioning-id".into(),
        Value::String(operation.into()),
    );
    meta.insert("annotations".into(), Value::Object(annotations));
    root.insert("metadata".into(), Value::Object(meta));
    Ok(Prepared {
        collection: r.collection,
        path,
        body: Value::Object(root),
    })
}
/// Explicitly managed namespaced identity. RBAC grants remain separate.
pub struct ServiceAccount {
    pub name: String,
    pub automount_token: bool,
}
pub fn prepare_service_account(
    scope: Scope<'_>,
    account: &ServiceAccount,
    operation: &str,
) -> Result<Prepared, Error> {
    validate_operation(operation)?;
    if !super::label(scope.tenant)
        || scope.tenant.len() > 55
        || !super::label(&account.name)
        || account.name == "default"
        || scope.user.is_empty()
        || scope.user.len() > 255
        || scope.user.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let namespace = format!("tenant-{}", scope.tenant);
    let labels = super::o([
        ("app.kubernetes.io/managed-by", super::s("codetether")),
        ("codetether.run/tenant-id", super::s(scope.tenant)),
    ]);
    let metadata = super::metadata(&account.name, Some(&namespace), &labels, scope.user);
    let body = super::o([
        ("apiVersion", super::s("v1")),
        ("kind", super::s("ServiceAccount")),
        ("metadata", metadata),
        (
            "automountServiceAccountToken",
            Value::Bool(account.automount_token),
        ),
    ]);
    bind(
        super::Resource {
            collection: format!("/api/v1/namespaces/{namespace}/serviceaccounts"),
            body,
        },
        operation,
    )
}
impl Prepared {
    pub fn path(&self) -> &str {
        &self.path
    }
    /// Includes the operation and full desired configuration for durable storage.
    pub fn intent(&self) -> &Value {
        &self.body
    }

    /// Never retries a write, including a transport failure or HTTP conflict.
    pub fn create(
        &self,
        client: &LocalClient,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Receipt, Error> {
        let body = json::encode(&self.body);
        if body.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = client
            .post_json(&self.collection, body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if !authorize() {
            return Err(Error::OutcomeUnknown);
        }
        if response.status == 409 {
            return Err(Error::Conflict);
        }
        if response.status != 201 {
            return Err(Error::OutcomeUnknown);
        }
        let value = parse(&response.body).map_err(|_| Error::OutcomeUnknown)?;
        self.verify(&value).map_err(|_| Error::OutcomeUnknown)
    }

    /// Missing means a matching Kubernetes NotFound receipt, never a gateway 404.
    pub fn lookup(
        &self,
        client: &LocalClient,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Receipt>, Error> {
        self.read(client, &mut authorize)?
            .map(|value| self.verify(&value))
            .transpose()
    }
    fn read(
        &self,
        client: &LocalClient,
        authorize: &mut impl FnMut() -> bool,
    ) -> Result<Option<Value>, Error> {
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = client
            .get_json(&self.path)
            .map_err(|_| Error::Unavailable)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let value = parse(&response.body)?;
        if response.status == 200 {
            self.verify(&value)?;
            return Ok(Some(value));
        }
        if response.status == 404 && self.missing(&value) {
            return Ok(None);
        }
        Err(Error::Unavailable)
    }
    fn missing(&self, v: &Value) -> bool {
        let Value::Object(root) = v else {
            return false;
        };
        let Some(Value::Object(details)) = root.get("details") else {
            return false;
        };
        root.get("kind").and_then(as_str) == Some("Status")
            && root.get("reason").and_then(as_str) == Some("NotFound")
            && details.get("name").and_then(as_str) == self.path.rsplit('/').next()
            && details.get("kind").and_then(as_str) == self.collection.rsplit('/').next()
    }
    fn verify(&self, actual: &Value) -> Result<Receipt, Error> {
        if !contains(actual, &self.body, &mut Vec::new()) {
            return Err(Error::Conflict);
        }
        let Value::Object(root) = actual else {
            return Err(Error::Conflict);
        };
        let Some(Value::Object(meta)) = root.get("metadata") else {
            return Err(Error::Conflict);
        };
        if !matches!(meta.get("deletionTimestamp"), None | Some(Value::Null)) {
            return Err(Error::Conflict);
        }
        let field = |key| {
            meta.get(key)
                .and_then(as_str)
                .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
                .map(str::to_owned)
                .ok_or(Error::Conflict)
        };
        Ok(Receipt {
            uid: field("uid")?,
            resource_version: field("resourceVersion")?,
        })
    }
}
fn as_str(v: &Value) -> Option<&str> {
    if let Value::String(s) = v {
        Some(s)
    } else {
        None
    }
}
fn parse(body: &[u8]) -> Result<Value, Error> {
    if body.len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    json::parse(std::str::from_utf8(body).map_err(|_| Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)
}
// Permit server-defaulted object fields, but not extra containers/env/mounts.
// Kubernetes canonicalizes 1000m to 1; normalize only container CPU quantities.
fn contains(actual: &Value, desired: &Value, path: &mut Vec<String>) -> bool {
    match (actual, desired) {
        (Value::Object(a), Value::Object(d)) => d.iter().all(|(k, v)| {
            path.push(k.clone());
            let result = a.get(k).is_some_and(|a| contains(a, v, path));
            path.pop();
            result
        }),
        (Value::Array(a), Value::Array(d)) => {
            a.len() == d.len() && a.iter().zip(d).all(|(a, d)| contains(a, d, path))
        }
        (Value::String(a), Value::String(d))
            if path.len() == 7
                && path[..5] == ["spec", "template", "spec", "containers", "resources"]
                && matches!(path[5].as_str(), "requests" | "limits")
                && path[6] == "cpu" =>
        {
            crate::instance_scaling::quantity_matches(a, d)
        }
        _ => actual == desired,
    }
}
#[cfg(test)]
mod tests;
