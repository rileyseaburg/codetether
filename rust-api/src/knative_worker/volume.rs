//! Persistent workspace claims shared by sessions in one tenant/workspace.
use super::{
    Scope, label,
    provision::{Error, ensure_one},
};
use crate::{
    http::client::LocalClient,
    json::{Object, Value},
};

pub struct Config<'a> {
    /// Explicit trusted claim name, allowing existing workspace data to be retained.
    pub name: &'a str,
    /// Canonical Kubernetes storage quantity, e.g. `20Gi`.
    pub size: &'a str,
    /// None selects the cluster default; Some("") explicitly selects no class.
    pub storage_class: Option<&'a str>,
    pub access_modes: &'a [&'a str],
}
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub name: String,
    pub uid: String,
}

/// Requires the caller's durable provisioning attempt and authorization of the
/// workspace. Does not resize, replace, delete, or wait for a volume to bind.
pub fn ensure(
    client: &LocalClient,
    scope: &Scope<'_>,
    config: &Config<'_>,
    mut authorize: impl FnMut() -> bool,
) -> Result<Receipt, Error> {
    let desired = manifest(scope, config)?;
    let collection = format!(
        "/api/v1/namespaces/{}/persistentvolumeclaims",
        scope.namespace
    );
    let uid = ensure_one(client, &collection, &desired, &mut authorize)?;
    Ok(Receipt {
        name: config.name.into(),
        uid,
    })
}
pub fn manifest(scope: &Scope<'_>, config: &Config<'_>) -> Result<Value, Error> {
    scope.service_name().map_err(|_| Error::Invalid)?;
    if !label(config.name, 63)
        || config.size.is_empty()
        || config.size.len() > 64
        || !config
            .size
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        || config.storage_class.is_some_and(|v| {
            !v.is_empty() && (v.len() > 253 || v.split('.').any(|part| !label(part, 63)))
        })
        || config.access_modes.is_empty()
        || config.access_modes.len() > 3
        || config.access_modes.iter().enumerate().any(|(i, m)| {
            !matches!(
                *m,
                "ReadWriteOnce" | "ReadOnlyMany" | "ReadWriteMany" | "ReadWriteOncePod"
            ) || config.access_modes[..i].contains(m)
        })
        || (config.access_modes.contains(&"ReadWriteOncePod") && config.access_modes.len() != 1)
    {
        return Err(Error::Invalid);
    }
    let labels = Object::from([
        (
            "app.kubernetes.io/managed-by".into(),
            Value::String("a2a-server-knative-spawner".into()),
        ),
        (
            "codetether.run/workspace".into(),
            Value::String(scope.workspace.into()),
        ),
        (
            "codetether.run/tenant".into(),
            Value::String(scope.tenant.into()),
        ),
    ]);
    let mut spec = Object::from([
        (
            "accessModes".into(),
            Value::Array(
                config
                    .access_modes
                    .iter()
                    .map(|v| Value::String((*v).into()))
                    .collect(),
            ),
        ),
        ("volumeMode".into(), Value::String("Filesystem".into())),
        (
            "resources".into(),
            Value::Object(Object::from([(
                "requests".into(),
                Value::Object(Object::from([(
                    "storage".into(),
                    Value::String(config.size.into()),
                )])),
            )])),
        ),
    ]);
    if let Some(class) = config.storage_class {
        spec.insert("storageClassName".into(), Value::String(class.into()));
    }
    Ok(Value::Object(Object::from([
        ("apiVersion".into(), Value::String("v1".into())),
        ("kind".into(), Value::String("PersistentVolumeClaim".into())),
        (
            "metadata".into(),
            Value::Object(Object::from([
                ("name".into(), Value::String(config.name.into())),
                ("namespace".into(), Value::String(scope.namespace.into())),
                ("labels".into(), Value::Object(labels)),
            ])),
        ),
        ("spec".into(), Value::Object(spec)),
    ])))
}
#[cfg(test)]
mod tests;
