//! Explicit, version-pinned copies of operator-approved Kubernetes secrets.
//! Plans contain references only; credential data never enters a durable intent.
use super::{
    Scope,
    api::{Error, Receipt},
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
#[derive(Clone, Copy)]
pub enum Kind {
    Opaque,
    DockerConfigJson,
    DockerConfig,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Opaque => "Opaque",
            Self::DockerConfigJson => "kubernetes.io/dockerconfigjson",
            Self::DockerConfig => "kubernetes.io/dockercfg",
        }
    }
}
pub struct Source<'a> {
    pub namespace: &'a str,
    pub name: &'a str,
    pub uid: &'a str,
    pub resource_version: &'a str,
    pub kind: Kind,
}
pub struct Plan {
    source: Value,
    metadata: Value,
    kind: Kind,
    source_path: String,
    collection: String,
    target_path: String,
}
fn string(s: impl Into<String>) -> Value {
    Value::String(s.into())
}
fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(Object::from_iter(
        entries.into_iter().map(|(k, v)| (k.into(), v)),
    ))
}
fn name(s: &str) -> bool {
    s.len() <= 253 && s.split('.').all(super::label)
}
fn reference(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control)
}
impl Plan {
    pub fn new(
        source: Source<'_>,
        scope: Scope<'_>,
        target: &str,
        operation: &str,
    ) -> Result<Self, Error> {
        if !super::label(source.namespace)
            || !name(source.name)
            || !name(target)
            || !super::label(scope.tenant)
            || scope.tenant.len() > 55
            || !reference(scope.user)
            || !reference(source.uid)
            || !reference(source.resource_version)
            || operation.is_empty()
            || operation.len() > 128
            || !operation
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(Error::Invalid);
        }
        let namespace = format!("tenant-{}", scope.tenant);
        if source.namespace == namespace {
            return Err(Error::Invalid);
        }
        let metadata = object([
            ("name", string(target)),
            ("namespace", string(&namespace)),
            (
                "labels",
                object([
                    ("app.kubernetes.io/managed-by", string("codetether")),
                    ("codetether.run/tenant-id", string(scope.tenant)),
                ]),
            ),
            (
                "annotations",
                object([
                    ("codetether.run/user-id", string(scope.user)),
                    ("codetether.run/provisioning-id", string(operation)),
                    ("codetether.run/source-uid", string(source.uid)),
                    (
                        "codetether.run/source-version",
                        string(source.resource_version),
                    ),
                ]),
            ),
        ]);
        let collection = format!("/api/v1/namespaces/{namespace}/secrets");
        Ok(Self {
            source: object([
                ("namespace", string(source.namespace)),
                ("name", string(source.name)),
                ("uid", string(source.uid)),
                ("resourceVersion", string(source.resource_version)),
            ]),
            metadata,
            kind: source.kind,
            source_path: format!(
                "/api/v1/namespaces/{}/secrets/{}",
                source.namespace, source.name
            ),
            target_path: format!("{collection}/{target}"),
            collection,
        })
    }
    pub fn path(&self) -> &str {
        &self.target_path
    }
    /// Safe to persist: no secret values or hashes of credential data.
    pub fn intent(&self) -> Value {
        object([
            ("source", self.source.clone()),
            ("target", self.metadata.clone()),
            ("type", string(self.kind.name())),
        ])
    }
    fn load(
        &self,
        client: &LocalClient,
        authorize: &mut impl FnMut() -> bool,
    ) -> Result<Value, Error> {
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = client
            .get_json(&self.source_path)
            .map_err(|_| Error::Unavailable)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let root = parse(&response.body)?;
        let root = map(&root)?;
        let meta = map(root.get("metadata").ok_or(Error::Conflict)?)?;
        if text(root, "apiVersion") != Ok("v1")
            || text(root, "kind") != Ok("Secret")
            || text(root, "type") != Ok(self.kind.name())
            || !subset(&Value::Object(meta.clone()), &self.source)
            || !matches!(meta.get("deletionTimestamp"), None | Some(Value::Null))
        {
            return Err(Error::Conflict);
        }
        let data = map(root.get("data").ok_or(Error::Conflict)?)?;
        if data.len() > 256
            || data.iter().any(|(k, v)| {
                k.is_empty()
                    || k.len() > 253
                    || !k
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    || !matches!(v,Value::String(s) if encoded(s))
            })
        {
            return Err(Error::Conflict);
        }
        let key = match self.kind {
            Kind::Opaque => None,
            Kind::DockerConfigJson => Some(".dockerconfigjson"),
            Kind::DockerConfig => Some(".dockercfg"),
        };
        if key.is_some_and(|key| !data.contains_key(key)) {
            return Err(Error::Conflict);
        }
        Ok(object([
            ("apiVersion", string("v1")),
            ("kind", string("Secret")),
            ("metadata", self.metadata.clone()),
            ("type", string(self.kind.name())),
            ("immutable", Value::Bool(true)),
            ("data", Value::Object(data.clone())),
        ]))
    }
    /// Caller must commit the reference-only intent before this single write.
    pub fn create(
        &self,
        client: &LocalClient,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Receipt, Error> {
        let desired = self.load(client, &mut authorize)?;
        let body = json::encode(&desired);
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
        let actual = parse(&response.body).map_err(|_| Error::OutcomeUnknown)?;
        verify(&actual, &desired).map_err(|_| Error::OutcomeUnknown)
    }
    /// Replays only inspect; they never adopt by name or repeat creation.
    pub fn inspect(
        &self,
        client: &LocalClient,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Receipt>, Error> {
        let desired = self.load(client, &mut authorize)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let response = client
            .get_json(&self.target_path)
            .map_err(|_| Error::Unavailable)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        let value = parse(&response.body)?;
        if response.status == 200 {
            return verify(&value, &desired).map(Some);
        }
        let root = map(&value)?;
        if response.status == 404
            && text(root, "kind") == Ok("Status")
            && text(root, "reason") == Ok("NotFound")
            && root
                .get("details")
                .and_then(|d| map(d).ok())
                .is_some_and(|d| {
                    text(d, "kind") == Ok("secrets")
                        && text(d, "name").ok() == self.target_path.rsplit('/').next()
                })
        {
            return Ok(None);
        }
        Err(Error::Unavailable)
    }
}
fn map(v: &Value) -> Result<&Object, Error> {
    if let Value::Object(o) = v {
        Ok(o)
    } else {
        Err(Error::Conflict)
    }
}
fn text<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Conflict),
    }
}
fn parse(body: &[u8]) -> Result<Value, Error> {
    json::parse(std::str::from_utf8(body).map_err(|_| Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)
}
fn subset(a: &Value, d: &Value) -> bool {
    match (a, d) {
        (Value::Object(a), Value::Object(d)) => d
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|a| subset(a, v))),
        _ => a == d,
    }
}
fn verify(actual: &Value, desired: &Value) -> Result<Receipt, Error> {
    let root = map(actual)?;
    let meta = map(root.get("metadata").ok_or(Error::Conflict)?)?;
    // Data must match exactly, including absence of unexpected credential keys.
    if !subset(actual, desired)
        || root.get("data") != map(desired)?.get("data")
        || !matches!(meta.get("deletionTimestamp"), None | Some(Value::Null))
    {
        return Err(Error::Conflict);
    }
    let uid = text(meta, "uid")?;
    let version = text(meta, "resourceVersion")?;
    if !reference(uid) || !reference(version) {
        return Err(Error::Conflict);
    }
    Ok(Receipt {
        uid: uid.into(),
        resource_version: version.into(),
    })
}
fn encoded(s: &str) -> bool {
    if !s.len().is_multiple_of(4) {
        return false;
    }
    let raw = s.trim_end_matches('=');
    let padding = s.len() - raw.len();
    if padding > 2
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return false;
    }
    let last = raw.bytes().last().and_then(|b| {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .iter()
            .position(|x| *x == b)
    });
    match padding {
        0 => true,
        1 => last.is_some_and(|v| v & 3 == 0),
        2 => last.is_some_and(|v| v & 15 == 0),
        _ => false,
    }
}
#[cfg(test)]
mod tests;

/// Operator configuration contains references, never copied credential values.
pub struct Copy {
    pub source_namespace: String,
    pub source_name: String,
    pub source_uid: String,
    pub source_version: String,
    pub target: String,
    pub kind: Kind,
}
pub fn prepare_copies(
    copies: &[Copy],
    scope: Scope<'_>,
    operation: &str,
) -> Result<Vec<Plan>, Error> {
    if copies.len() > 16 {
        return Err(Error::Invalid);
    }
    let mut names = std::collections::BTreeSet::new();
    copies
        .iter()
        .map(|copy| {
            if !names.insert(&copy.target) {
                return Err(Error::Invalid);
            }
            Plan::new(
                Source {
                    namespace: &copy.source_namespace,
                    name: &copy.source_name,
                    uid: &copy.source_uid,
                    resource_version: &copy.source_version,
                    kind: copy.kind,
                },
                scope,
                &copy.target,
                operation,
            )
        })
        .collect()
}
