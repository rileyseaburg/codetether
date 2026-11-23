//! Tenant-scoped paginated Service inventory. Observations are not deletion permits.
use super::{Observation, Scope, child, label, label_value, object, observe, string};
use crate::{
    http::client::LocalClient,
    json::{self, Value},
    timestamp::ProtoTimestamp,
};
use std::collections::BTreeSet;
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Expired,
    Inconsistent,
    Limit,
}
pub struct Worker {
    pub session: String,
    pub workspace: String,
    pub created_at: String,
    pub deleting: bool,
    pub observation: Observation,
}
pub struct Pager {
    namespace: String,
    tenant: String,
    limit: usize,
    continuation: String,
    version: Option<String>,
    seen: BTreeSet<String>,
    tokens: BTreeSet<String>,
    pages: usize,
    done: bool,
}
impl Pager {
    pub fn new(namespace: &str, tenant: &str, limit: usize) -> Result<Self, Error> {
        if !label(namespace, 63) || !label_value(tenant) || !(1..=128).contains(&limit) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            namespace: namespace.into(),
            tenant: tenant.into(),
            limit,
            continuation: String::new(),
            version: None,
            seen: BTreeSet::new(),
            tokens: BTreeSet::new(),
            pages: 0,
            done: false,
        })
    }
    pub fn complete(&self) -> bool {
        self.done
    }
    pub fn resource_version(&self) -> Option<&str> {
        self.version.as_deref()
    }
    /// No redirects, retries, or automatic restart after an expired snapshot.
    /// Cursor state is committed only after the whole response passes validation.
    pub fn next(
        &mut self,
        client: &LocalClient,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Vec<Worker>, Error> {
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if self.done {
            return Ok(vec![]);
        }
        if self.pages >= 128 {
            return Err(Error::Limit);
        }
        let selector = format!(
            "codetether.run/tenant={},codetether.run/session",
            self.tenant
        );
        let path = format!(
            "/apis/serving.knative.dev/v1/namespaces/{}/services?limit={}&labelSelector={}&continue={}",
            self.namespace,
            self.limit,
            component(&selector),
            component(&self.continuation)
        );
        let response = client.get_json(&path).map_err(|_| Error::Unavailable)?;
        if !authorize() {
            return Err(Error::Forbidden);
        }
        if response.status == 410 {
            return Err(Error::Expired);
        }
        if response.status != 200 || response.body.len() > 1024 * 1024 {
            return Err(Error::Unavailable);
        }
        let value =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
                .map_err(|_| Error::Unavailable)?;
        self.accept(&value)
    }
    fn accept(&mut self, value: &Value) -> Result<Vec<Worker>, Error> {
        let root = object(value).map_err(|_| Error::Unavailable)?;
        if string(root, "apiVersion").ok() != Some("serving.knative.dev/v1")
            || string(root, "kind").ok() != Some("ServiceList")
        {
            return Err(Error::Unavailable);
        }
        let metadata = child(root, "metadata").map_err(|_| Error::Unavailable)?;
        let version = string(metadata, "resourceVersion").map_err(|_| Error::Unavailable)?;
        if !bounded(version, 1024) || self.version.as_ref().is_some_and(|v| v != version) {
            return Err(Error::Inconsistent);
        }
        let continuation = match metadata.get("continue") {
            None => "",
            Some(Value::String(s)) if s.is_empty() || bounded(s, 2048) => s,
            _ => return Err(Error::Unavailable),
        };
        if !continuation.is_empty() && self.tokens.contains(continuation) {
            return Err(Error::Inconsistent);
        }
        let Some(Value::Array(items)) = root.get("items") else {
            return Err(Error::Unavailable);
        };
        if items.len() > self.limit || self.seen.len() + items.len() > 16384 {
            return Err(Error::Limit);
        }
        let mut names = BTreeSet::new();
        let mut result = Vec::new();
        for item in items {
            let root = object(item).map_err(|_| Error::Unavailable)?;
            let metadata = child(root, "metadata").map_err(|_| Error::Unavailable)?;
            let labels = child(metadata, "labels").map_err(|_| Error::Unavailable)?;
            let session = string(labels, "codetether.run/session").map_err(|_| Error::Forbidden)?;
            let workspace =
                string(labels, "codetether.run/codebase").map_err(|_| Error::Forbidden)?;
            let scope = Scope {
                namespace: &self.namespace,
                tenant: &self.tenant,
                session,
                workspace,
            };
            let observation = observe(&scope, item).map_err(|e| {
                if e == super::Error::Forbidden {
                    Error::Forbidden
                } else {
                    Error::Unavailable
                }
            })?;
            if self.seen.contains(session) || !names.insert(session.to_owned()) {
                return Err(Error::Inconsistent);
            }
            let created_at =
                string(metadata, "creationTimestamp").map_err(|_| Error::Unavailable)?;
            ProtoTimestamp::parse(created_at).map_err(|_| Error::Unavailable)?;
            let deleting = match metadata.get("deletionTimestamp") {
                None | Some(Value::Null) => false,
                Some(Value::String(s)) => {
                    ProtoTimestamp::parse(s).map_err(|_| Error::Unavailable)?;
                    true
                }
                _ => return Err(Error::Unavailable),
            };
            result.push(Worker {
                session: session.into(),
                workspace: workspace.into(),
                created_at: created_at.into(),
                deleting,
                observation,
            });
        }
        self.seen.extend(names);
        self.pages += 1;
        self.version = Some(version.into());
        self.continuation = continuation.into();
        self.done = continuation.is_empty();
        if !self.done {
            self.tokens.insert(continuation.into());
        }
        Ok(result)
    }
}
fn bounded(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
fn component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            write!(&mut out, "%{b:02X}").expect("string");
        }
    }
    out
}
#[cfg(test)]
mod tests;
