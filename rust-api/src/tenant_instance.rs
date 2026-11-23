//! Kubernetes instance manifests from an operator-owned pod spec. Rendering has
//! no network effects; the provisioning coordinator must journal and authorize it.
pub mod api;
pub mod secret;
use crate::{
    instance_scaling::Plan as Tier,
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
}
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub tenant: &'a str,
    pub user: &'a str,
    pub slug: &'a str,
}
#[derive(Clone, Copy)]
pub enum Routing<'a> {
    Gateway {
        name: &'a str,
        namespace: &'a str,
        section: &'a str,
    },
    Ingress {
        class: &'a str,
        issuer: &'a str,
    },
}
#[derive(Clone, Copy)]
pub struct Config<'a> {
    /// Complete pod spec including images, identity/config mounts and gateway
    /// sidecars. No ambient image or secret source is inferred.
    pub pod: &'a Object,
    pub domain: &'a str,
    pub port: u16,
    pub routing: Routing<'a>,
}
pub struct Resource {
    pub collection: String,
    pub body: Value,
}
pub struct Rendered {
    pub namespace: String,
    pub deployment: String,
    pub service: String,
    pub hostname: String,
    pub resources: Vec<Resource>,
}
fn s(v: impl Into<String>) -> Value {
    Value::String(v.into())
}
fn o<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(Object::from_iter(
        entries.into_iter().map(|(k, v)| (k.into(), v)),
    ))
}
fn a(values: impl IntoIterator<Item = Value>) -> Value {
    Value::Array(values.into_iter().collect())
}
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn text<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn object(v: &Value) -> Result<&Object, Error> {
    match v {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn metadata(name: &str, namespace: Option<&str>, labels: &Value, user: &str) -> Value {
    let mut m = Object::from([
        ("name".into(), s(name)),
        ("labels".into(), labels.clone()),
        (
            "annotations".into(),
            o([("codetether.run/user-id", s(user))]),
        ),
    ]);
    if let Some(ns) = namespace {
        m.insert("namespace".into(), s(ns));
    }
    Value::Object(m)
}
fn resource(
    api: &str,
    kind: &str,
    meta: Value,
    spec: Option<Value>,
    collection: String,
) -> Resource {
    let mut body = Object::from([
        ("apiVersion".into(), s(api)),
        ("kind".into(), s(kind)),
        ("metadata".into(), meta),
    ]);
    if let Some(spec) = spec {
        body.insert("spec".into(), spec);
    }
    Resource {
        collection,
        body: Value::Object(body),
    }
}
pub fn render(scope: Scope<'_>, config: Config<'_>, tier: Tier) -> Result<Rendered, Error> {
    if !label(scope.tenant)
        || scope.tenant.len() > 55
        || !label(scope.slug)
        || scope.user.is_empty()
        || scope.user.len() > 255
        || scope.user.chars().any(char::is_control)
        || config.port == 0
        || !config.domain.contains('.')
        || !config.domain.split('.').all(label)
    {
        return Err(Error::Invalid);
    }
    let namespace = format!("tenant-{}", scope.tenant);
    let deployment = format!("a2a-{}", scope.tenant);
    let service = format!("{deployment}-svc");
    let hostname = format!("{}.{}", scope.slug, config.domain);
    if hostname.len() > 253 || json::encode(&Value::Object(config.pod.clone())).len() > 262144 {
        return Err(Error::Invalid);
    }
    let labels = o([
        ("app", s(&deployment)),
        ("app.kubernetes.io/managed-by", s("codetether")),
        ("codetether.run/tenant-id", s(scope.tenant)),
    ]);
    let selector = o([
        ("app", s(&deployment)),
        ("codetether.run/tenant-id", s(scope.tenant)),
    ]);
    let (replicas, cpu_request, cpu_limit, memory_request, memory_limit) = tier.resources();
    let mut pod = config.pod.clone();
    let Some(Value::Array(containers)) = pod.remove("containers") else {
        return Err(Error::Invalid);
    };
    if containers.is_empty() || containers.len() > 32 {
        return Err(Error::Invalid);
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut found = false;
    let mut updated = Vec::new();
    for container in containers {
        let mut container = object(&container)?.clone();
        let name = text(&container, "name")?.to_owned();
        let image = text(&container, "image")?;
        if !label(&name)
            || !seen.insert(name.clone())
            || image.is_empty()
            || image.len() > 2048
            || image.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::Invalid);
        }
        if name == "a2a-server" {
            found = true;
            let env = match container.remove("env") {
                None => vec![],
                Some(Value::Array(v)) => v,
                _ => return Err(Error::Invalid),
            };
            let mut bound = Vec::new();
            for e in env {
                let name = text(object(&e)?, "name")?;
                if !matches!(name, "TENANT_ID" | "USER_ID") {
                    bound.push(e);
                }
            }
            bound.extend([
                o([("name", s("TENANT_ID")), ("value", s(scope.tenant))]),
                o([("name", s("USER_ID")), ("value", s(scope.user))]),
            ]);
            container.insert("env".into(), a(bound));
            let mut resources = match container.remove("resources") {
                None => Object::new(),
                Some(Value::Object(v)) => v,
                _ => return Err(Error::Invalid),
            };
            for (key, cpu, memory) in [
                ("requests", cpu_request, memory_request),
                ("limits", cpu_limit, memory_limit),
            ] {
                let mut quantities = match resources.remove(key) {
                    None => Object::new(),
                    Some(Value::Object(v)) => v,
                    _ => return Err(Error::Invalid),
                };
                quantities.insert("cpu".into(), s(cpu));
                quantities.insert("memory".into(), s(memory));
                resources.insert(key.into(), Value::Object(quantities));
            }
            container.insert("resources".into(), Value::Object(resources));
        }
        updated.push(Value::Object(container));
    }
    if !found {
        return Err(Error::Invalid);
    }
    pod.insert("containers".into(), a(updated));
    let mut resources = vec![
        resource(
            "v1",
            "Namespace",
            metadata(&namespace, None, &labels, scope.user),
            None,
            "/api/v1/namespaces".into(),
        ),
        resource(
            "apps/v1",
            "Deployment",
            metadata(&deployment, Some(&namespace), &labels, scope.user),
            Some(o([
                ("replicas", replicas.into()),
                ("selector", o([("matchLabels", selector.clone())])),
                (
                    "template",
                    o([
                        ("metadata", o([("labels", labels.clone())])),
                        ("spec", Value::Object(pod)),
                    ]),
                ),
            ])),
            format!("/apis/apps/v1/namespaces/{namespace}/deployments"),
        ),
        resource(
            "v1",
            "Service",
            metadata(&service, Some(&namespace), &labels, scope.user),
            Some(o([
                ("type", s("ClusterIP")),
                ("selector", selector),
                (
                    "ports",
                    a([o([
                        ("name", s("http")),
                        ("protocol", s("TCP")),
                        ("port", u64::from(config.port).into()),
                        ("targetPort", u64::from(config.port).into()),
                    ])]),
                ),
            ])),
            format!("/api/v1/namespaces/{namespace}/services"),
        ),
    ];
    let route = match config.routing {
        Routing::Gateway {
            name,
            namespace: gateway_namespace,
            section,
        } => {
            if ![name, gateway_namespace, section].iter().all(|v| label(v)) {
                return Err(Error::Invalid);
            }
            resource(
                "gateway.networking.k8s.io/v1",
                "HTTPRoute",
                metadata(&deployment, Some(&namespace), &labels, scope.user),
                Some(o([
                    (
                        "parentRefs",
                        a([o([
                            ("group", s("gateway.networking.k8s.io")),
                            ("kind", s("Gateway")),
                            ("name", s(name)),
                            ("namespace", s(gateway_namespace)),
                            ("sectionName", s(section)),
                        ])]),
                    ),
                    ("hostnames", a([s(&hostname)])),
                    (
                        "rules",
                        a([o([
                            (
                                "matches",
                                a([o([(
                                    "path",
                                    o([("type", s("PathPrefix")), ("value", s("/"))]),
                                )])]),
                            ),
                            (
                                "backendRefs",
                                a([o([
                                    ("name", s(&service)),
                                    ("port", u64::from(config.port).into()),
                                ])]),
                            ),
                        ])]),
                    ),
                ])),
                format!("/apis/gateway.networking.k8s.io/v1/namespaces/{namespace}/httproutes"),
            )
        }
        Routing::Ingress { class, issuer } => {
            if !label(class) || !label(issuer) {
                return Err(Error::Invalid);
            }
            let Value::Object(mut meta) =
                metadata(&deployment, Some(&namespace), &labels, scope.user)
            else {
                unreachable!()
            };
            meta.insert(
                "annotations".into(),
                o([
                    ("codetether.run/user-id", s(scope.user)),
                    ("cert-manager.io/cluster-issuer", s(issuer)),
                    ("nginx.ingress.kubernetes.io/ssl-redirect", s("true")),
                ]),
            );
            resource(
                "networking.k8s.io/v1",
                "Ingress",
                Value::Object(meta),
                Some(o([
                    ("ingressClassName", s(class)),
                    (
                        "tls",
                        a([o([
                            ("hosts", a([s(&hostname)])),
                            ("secretName", s(format!("{deployment}-tls"))),
                        ])]),
                    ),
                    (
                        "rules",
                        a([o([
                            ("host", s(&hostname)),
                            (
                                "http",
                                o([(
                                    "paths",
                                    a([o([
                                        ("path", s("/")),
                                        ("pathType", s("Prefix")),
                                        (
                                            "backend",
                                            o([(
                                                "service",
                                                o([
                                                    ("name", s(&service)),
                                                    (
                                                        "port",
                                                        o([(
                                                            "number",
                                                            u64::from(config.port).into(),
                                                        )]),
                                                    ),
                                                ]),
                                            )]),
                                        ),
                                    ])]),
                                )]),
                            ),
                        ])]),
                    ),
                ])),
                format!("/apis/networking.k8s.io/v1/namespaces/{namespace}/ingresses"),
            )
        }
    };
    resources.push(route);
    Ok(Rendered {
        namespace,
        deployment,
        service,
        hostname,
        resources,
    })
}
