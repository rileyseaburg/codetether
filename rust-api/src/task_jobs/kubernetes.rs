//! Kubernetes batch/v1 via an operator-configured loopback TLS/auth gateway.
//! No redirect following or automatic write retry. The runtime must hold its
//! admission lock and persist launch intent before calling create.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{
    collections::BTreeSet,
    net::SocketAddr,
    time::{Duration, Instant},
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Binding,
    Unavailable,
    OutcomeUnknown,
}
pub struct Scope<'a> {
    pub name: &'a str,
    pub task: &'a str,
    pub workspace: &'a str,
}
pub struct Client {
    http: LocalClient,
    namespace: String,
}
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
fn object<'a>(o: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match o.get(key) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Unavailable),
    }
}
fn parse(body: &[u8]) -> Result<Object, Error> {
    match json::parse(std::str::from_utf8(body).map_err(|_| Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)?
    {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Unavailable),
    }
}
fn label(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.as_bytes()[s.len() - 1].is_ascii_alphanumeric()
}
fn opaque(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control)
}
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn scope_valid(scope: &Scope<'_>) -> bool {
    label(scope.name, 63)
        && scope.name.starts_with("ct-task-")
        && opaque(scope.task)
        && opaque(scope.workspace)
}
fn authorized(check: &mut impl FnMut() -> bool) -> Result<(), Error> {
    if check() {
        Ok(())
    } else {
        Err(Error::Forbidden)
    }
}
/// Server-side defaults may add fields, but cannot replace requested values.
pub(crate) fn includes(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|x| includes(x, v))),
        (Value::Array(a), Value::Array(e)) => {
            a.len() == e.len() && a.iter().zip(e).all(|(a, e)| includes(a, e))
        }
        _ => actual == expected,
    }
}
impl Client {
    pub fn new(address: SocketAddr, token: &str, namespace: &str) -> Result<Self, Error> {
        if !label(namespace, 63) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            http: LocalClient::new(address, Duration::from_secs(10))
                .map_err(|_| Error::Invalid)?
                .with_bearer(token)
                .map_err(|_| Error::Invalid)?,
            namespace: namespace.into(),
        })
    }
    fn root(&self) -> String {
        format!("/apis/batch/v1/namespaces/{}/jobs", self.namespace)
    }
    fn validate_job(&self, job: &Object) -> Result<(), Error> {
        if text(job, "apiVersion")? != "batch/v1" || text(job, "kind")? != "Job" {
            return Err(Error::Binding);
        }
        let meta = object(job, "metadata")?;
        if text(meta, "namespace")? != self.namespace
            || !label(text(meta, "name")?, 63)
            || !opaque(text(meta, "uid")?)
            || !opaque(text(meta, "resourceVersion")?)
            || text(object(meta, "labels")?, "codetether.io/task-job")? != "true"
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
    fn bound(&self, job: &Object, scope: &Scope<'_>) -> Result<(), Error> {
        self.validate_job(job)?;
        let meta = object(job, "metadata")?;
        let annotations = object(meta, "annotations")?;
        if text(meta, "name")? != scope.name
            || text(annotations, "codetether.io/task-id")? != scope.task
            || text(annotations, "codetether.io/workspace-id")? != scope.workspace
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
    /// Return the complete consistent collection, or no collection at all.
    /// A 410, changed resourceVersion, duplicate name/UID or continuation cycle
    /// invalidates the scan; admission must wait for a fresh scan.
    pub fn list(&self, authorize: impl FnMut() -> bool) -> Result<Vec<Object>, Error> {
        self.collection(
            &format!(
                "{}?labelSelector=codetether.io%2Ftask-job%3Dtrue&limit=100",
                self.root()
            ),
            "batch/v1",
            "JobList",
            |job| self.validate_job(job),
            authorize,
        )
    }
    fn collection(
        &self,
        root: &str,
        api: &str,
        kind: &str,
        validate: impl Fn(&Object) -> Result<(), Error>,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Vec<Object>, Error> {
        let started = Instant::now();
        let mut cursor = String::new();
        let mut cursors = BTreeSet::new();
        let mut version = None;
        let mut names = BTreeSet::new();
        let mut uids = BTreeSet::new();
        let mut all = Vec::new();
        let mut bytes = 0;
        for _ in 0..100 {
            if started.elapsed() >= Duration::from_secs(30) {
                return Err(Error::Unavailable);
            }
            let mut path = root.to_owned();
            if !cursor.is_empty() {
                path.push_str("&continue=");
                path.push_str(&encode(&cursor));
            }
            authorized(&mut authorize)?;
            let response = self.http.get_json(&path).map_err(|_| Error::Unavailable)?;
            authorized(&mut authorize)?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            bytes += response.body.len();
            if bytes > 64 * 1024 * 1024 {
                return Err(Error::Unavailable);
            }
            let page = parse(&response.body)?;
            if text(&page, "apiVersion")? != api || text(&page, "kind")? != kind {
                return Err(Error::Binding);
            }
            let meta = object(&page, "metadata")?;
            let rv = text(meta, "resourceVersion")?;
            if !opaque(rv) || version.as_ref().is_some_and(|v| v != rv) {
                return Err(Error::Unavailable);
            }
            version = Some(rv.to_owned());
            let next = match meta.get("continue") {
                None => "",
                Some(Value::String(s)) if s.len() <= 8192 && !s.chars().any(char::is_control) => s,
                _ => return Err(Error::Unavailable),
            };
            if let Some(count) = meta.get("remainingItemCount") {
                let Value::Number(count) = count else {
                    return Err(Error::Unavailable);
                };
                let count = count
                    .as_str()
                    .parse::<u64>()
                    .map_err(|_| Error::Unavailable)?;
                if next.is_empty() && count != 0 {
                    return Err(Error::Unavailable);
                }
            }
            let Some(Value::Array(items)) = page.get("items") else {
                return Err(Error::Unavailable);
            };
            if items.len() > 100 || all.len() + items.len() > 10000 {
                return Err(Error::Unavailable);
            }
            for item in items {
                let Value::Object(job) = item else {
                    return Err(Error::Unavailable);
                };
                validate(job)?;
                let meta = object(job, "metadata")?;
                if !names.insert(text(meta, "name")?.to_owned())
                    || !uids.insert(text(meta, "uid")?.to_owned())
                {
                    return Err(Error::Unavailable);
                }
                all.push(job.clone());
            }
            if next.is_empty() {
                return Ok(all);
            }
            if !cursors.insert(next.to_owned()) {
                return Err(Error::Unavailable);
            }
            cursor = next.into();
        }
        Err(Error::Unavailable)
    }
    pub fn lookup(
        &self,
        scope: &Scope<'_>,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Object>, Error> {
        if !scope_valid(scope) {
            return Err(Error::Invalid);
        }
        authorized(&mut authorize)?;
        let response = self
            .http
            .get_json(&format!("{}/{}", self.root(), scope.name))
            .map_err(|_| Error::Unavailable)?;
        authorized(&mut authorize)?;
        match response.status {
            404 => Ok(None),
            200 => {
                let job = parse(&response.body)?;
                self.bound(&job, scope)?;
                Ok(Some(job))
            }
            _ => Err(Error::Unavailable),
        }
    }
    pub fn template(
        &self,
        name: &str,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Object, Error> {
        if name.len() > 253 || !name.split('.').all(|part| label(part, 63)) {
            return Err(Error::Invalid);
        }
        authorized(&mut authorize)?;
        let response = self
            .http
            .get_json(&format!(
                "/api/v1/namespaces/{}/configmaps/{name}",
                self.namespace
            ))
            .map_err(|_| Error::Unavailable)?;
        authorized(&mut authorize)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let cm = parse(&response.body)?;
        let meta = object(&cm, "metadata")?;
        if text(&cm, "apiVersion")? != "v1"
            || text(&cm, "kind")? != "ConfigMap"
            || text(meta, "name")? != name
            || text(meta, "namespace")? != self.namespace
        {
            return Err(Error::Binding);
        }
        let template = parse(text(object(&cm, "data")?, "job.json")?.as_bytes())?;
        if text(&template, "apiVersion")? != "batch/v1" || text(&template, "kind")? != "Job" {
            return Err(Error::Binding);
        }
        Ok(template)
    }
    /// Attempt one POST only. Ambiguous outcomes require read-only lookup with
    /// the persisted intent. Never call create again to recover a lost response.
    pub fn create(
        &self,
        scope: &Scope<'_>,
        manifest: &Object,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Object, Error> {
        if !scope_valid(scope) {
            return Err(Error::Invalid);
        }
        let mut request = manifest.clone();
        if text(&request, "apiVersion")? != "batch/v1" || text(&request, "kind")? != "Job" {
            return Err(Error::Invalid);
        }
        let Some(Value::Object(mut meta)) = request.remove("metadata") else {
            return Err(Error::Invalid);
        };
        let annotations = object(&meta, "annotations")?;
        if text(&meta, "name")? != scope.name
            || text(annotations, "codetether.io/task-id")? != scope.task
            || text(annotations, "codetether.io/workspace-id")? != scope.workspace
            || text(object(&meta, "labels")?, "codetether.io/task-job")? != "true"
            || meta.contains_key("uid")
            || meta.contains_key("resourceVersion")
            || meta.contains_key("generateName")
            || meta
                .get("namespace")
                .is_some_and(|v| v != &Value::String(self.namespace.clone()))
        {
            return Err(Error::Binding);
        }
        meta.insert("namespace".into(), Value::String(self.namespace.clone()));
        request.insert("metadata".into(), Value::Object(meta));
        let expected = Value::Object(request);
        let body = json::encode(&expected);
        if body.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        authorized(&mut authorize)?;
        let response = self
            .http
            .post_json(&self.root(), body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 201 {
            return Err(Error::OutcomeUnknown);
        }
        // After the POST every failure is outcome-unknown, including revoked
        // authority: the runtime must retain the committed intent.
        let observed = (|| {
            authorized(&mut authorize)?;
            let posted = parse(&response.body)?;
            self.bound(&posted, scope)?;
            if !includes(&Value::Object(posted.clone()), &expected) {
                return Err(Error::Binding);
            }
            let current = self
                .lookup(scope, &mut authorize)?
                .ok_or(Error::Unavailable)?;
            if text(object(&current, "metadata")?, "uid")?
                != text(object(&posted, "metadata")?, "uid")?
                || !includes(&Value::Object(current.clone()), &expected)
            {
                return Err(Error::Binding);
            }
            Ok(current)
        })();
        observed.map_err(|_| Error::OutcomeUnknown)
    }
}

impl Client {
    /// Complete snapshot of Pods controlled by this exact Job UID. A name
    /// selector alone cannot distinguish a deleted Job from its replacement.
    pub fn pods(
        &self,
        scope: &Scope<'_>,
        job: &Object,
        authorize: impl FnMut() -> bool,
    ) -> Result<Vec<Object>, Error> {
        if !scope_valid(scope) {
            return Err(Error::Invalid);
        }
        self.bound(job, scope)?;
        let uid = text(object(job, "metadata")?, "uid")?;
        self.collection(
            &format!("/api/v1/namespaces/{}/pods?labelSelector=batch.kubernetes.io%2Fjob-name%3D{}&limit=100", self.namespace, encode(scope.name)),
            "v1", "PodList", |pod| {
                let meta = object(pod, "metadata")?;
                if text(pod, "apiVersion")? != "v1" || text(pod, "kind")? != "Pod"
                    || text(meta, "namespace")? != self.namespace
                    || !opaque(text(meta, "name")?) || !opaque(text(meta, "uid")?)
                    || !opaque(text(meta, "resourceVersion")?) {
                    return Err(Error::Binding)
                }
                let Some(Value::Array(owners)) = meta.get("ownerReferences") else { return Err(Error::Binding) };
                let mut controllers = 0;
                for owner in owners {
                    let Value::Object(owner) = owner else { return Err(Error::Binding) };
                    if owner.get("controller") == Some(&Value::Bool(true)) {
                        controllers += 1;
                        if text(owner, "apiVersion")? != "batch/v1" || text(owner, "kind")? != "Job"
                            || text(owner, "name")? != scope.name || text(owner, "uid")? != uid {
                            return Err(Error::Binding)
                        }
                    }
                }
                if controllers != 1 { return Err(Error::Binding) }
                Ok(())
            }, authorize,
        )
    }
    /// Caller must have durably recorded terminal evidence and cleanup
    /// eligibility. UID and resourceVersion prevent patching replacement or
    /// concurrently changed work. An uncertain response is never retried here.
    pub fn schedule_cleanup(
        &self,
        scope: &Scope<'_>,
        job: &Object,
        ttl: u32,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Object, Error> {
        if !scope_valid(scope) || ttl > i32::MAX as u32 {
            return Err(Error::Invalid);
        }
        self.bound(job, scope)?;
        let Some(Value::Array(conditions)) = object(job, "status")?.get("conditions") else {
            return Err(Error::Invalid);
        };
        if !conditions.iter().any(|c| matches!(c, Value::Object(c) if matches!(text(c,"type"), Ok("Complete" | "Failed")) && text(c,"status") == Ok("True"))) {
            return Err(Error::Invalid)
        }
        let meta = object(job, "metadata")?;
        let uid = text(meta, "uid")?;
        let rv = text(meta, "resourceVersion")?;
        let patch = Value::Object(Object::from([
            (
                "metadata".into(),
                Value::Object(Object::from([
                    ("uid".into(), Value::String(uid.into())),
                    ("resourceVersion".into(), Value::String(rv.into())),
                ])),
            ),
            (
                "spec".into(),
                Value::Object(Object::from([(
                    "ttlSecondsAfterFinished".into(),
                    Value::from(u64::from(ttl)),
                )])),
            ),
        ]));
        authorized(&mut authorize)?;
        let response = self
            .http
            .merge_patch_json(
                &format!("{}/{}", self.root(), scope.name),
                json::encode(&patch).as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        // Even rejection responses are conservatively reconciled by lookup.
        if response.status != 200 {
            return Err(Error::OutcomeUnknown);
        }
        let result = (|| {
            authorized(&mut authorize)?;
            let updated = parse(&response.body)?;
            self.bound(&updated, scope)?;
            if text(object(&updated, "metadata")?, "uid")? != uid
                || object(&updated, "spec")?.get("ttlSecondsAfterFinished")
                    != Some(&Value::from(u64::from(ttl)))
            {
                return Err(Error::Binding);
            }
            Ok(updated)
        })();
        result.map_err(|_| Error::OutcomeUnknown)
    }
}
