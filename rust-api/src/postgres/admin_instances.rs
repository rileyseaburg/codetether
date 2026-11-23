//! Read-only Kubernetes instance summaries using the standard namespace and pod APIs.
use super::{
    Transaction,
    admin_directory::authorize,
    execution_claim::{Error, command, rows},
    loop_http::Services,
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    policy::access::IdentityVerifier,
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
fn string<'a>(o: &'a Object, key: &str) -> Option<&'a str> {
    match o.get(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}
fn object<'a>(o: &'a Object, key: &str) -> Option<&'a Object> {
    match o.get(key) {
        Some(Value::Object(s)) => Some(s),
        _ => None,
    }
}
fn get(c: &LocalClient, path: &str) -> Result<Object, Error> {
    let r = c.get_json(path).map_err(|_| Error::Unavailable)?;
    if r.status != 200 {
        return Err(Error::Unavailable);
    }
    match json::parse(std::str::from_utf8(&r.body).map_err(|_| Error::Unavailable)?)
        .map_err(|_| Error::Unavailable)?
    {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Unavailable),
    }
}
fn component(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn namespace_valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}
fn pod_counts(c: &LocalClient, namespace: &str, deadline: Instant) -> Result<(u64, u64), Error> {
    if !namespace_valid(namespace) || Instant::now() >= deadline {
        return Err(Error::Unavailable);
    }
    let ns = get(c, &format!("/api/v1/namespaces/{namespace}"))?;
    if object(&ns, "metadata").and_then(|m| string(m, "name")) != Some(namespace) {
        return Err(Error::Unavailable);
    }
    let mut continuation = String::new();
    let mut seen = BTreeSet::new();
    let mut pods = BTreeSet::new();
    let mut version = None;
    let mut total = 0;
    let mut ready = 0;
    for _ in 0..100 {
        if Instant::now() >= deadline {
            return Err(Error::Unavailable);
        }
        let mut path = format!("/api/v1/namespaces/{namespace}/pods?limit=500");
        if !continuation.is_empty() {
            path.push_str("&continue=");
            path.push_str(&component(&continuation));
        }
        let page = get(c, &path)?;
        if string(&page, "kind") != Some("PodList") {
            return Err(Error::Unavailable);
        }
        let metadata = object(&page, "metadata").ok_or(Error::Unavailable)?;
        let current = string(metadata, "resourceVersion")
            .filter(|s| !s.is_empty())
            .ok_or(Error::Unavailable)?;
        if version.as_deref().is_some_and(|v| v != current) {
            return Err(Error::Unavailable);
        }
        version = Some(current.to_string());
        let Some(Value::Array(items)) = page.get("items") else {
            return Err(Error::Unavailable);
        };
        for item in items {
            let Value::Object(pod) = item else {
                return Err(Error::Unavailable);
            };
            let meta = object(pod, "metadata").ok_or(Error::Unavailable)?;
            if string(meta, "namespace") != Some(namespace) {
                return Err(Error::Unavailable);
            }
            let uid = string(meta, "uid")
                .filter(|s| !s.is_empty())
                .ok_or(Error::Unavailable)?;
            if !pods.insert(uid.to_string()) || pods.len() > 10000 {
                return Err(Error::Unavailable);
            }
            total += 1;
            let terminating = meta
                .get("deletionTimestamp")
                .is_some_and(|v| *v != Value::Null);
            let is_ready=object(pod,"status").and_then(|s|s.get("conditions")).is_some_and(|conditions|matches!(conditions,Value::Array(a) if a.iter().any(|v|matches!(v,Value::Object(o) if string(o,"type")==Some("Ready") && string(o,"status")==Some("True")))));
            if is_ready && !terminating {
                ready += 1;
            }
        }
        continuation = match metadata.get("continue") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) if s.len() <= 8192 => s.clone(),
            _ => return Err(Error::Unavailable),
        };
        if continuation.is_empty() {
            return Ok((total, ready));
        }
        if !seen.insert(continuation.clone()) {
            return Err(Error::Unavailable);
        }
    }
    Err(Error::Unavailable)
}
pub fn snapshot(
    identity: &impl IdentityVerifier,
    services: Services<'_>,
    client: Option<&LocalClient>,
) -> Result<Option<Object>, Error> {
    authorize(identity, &services)?;
    let Some(client) = client else {
        return Ok(None);
    };
    let mut c = services
        .database
        .connect()
        .map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    let tenants = rows(&mut c, include_str!("../../sql/admin_instances.sql"), &[])?;
    command(&mut c, "COMMIT", Transaction::Idle)?;
    drop(c);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut instances = Vec::new();
    let mut running = 0u64;
    let mut suspended = 0u64;
    let mut total = 0u64;
    let mut healthy = 0u64;
    for mut tenant in tenants {
        let ns = string(&tenant, "namespace").ok_or(Error::Unavailable)?;
        let counts = pod_counts(client, ns, deadline);
        let (state, n, r) = match counts {
            Ok((n, r)) => {
                total += n;
                healthy += r;
                if r > 0 {
                    running += 1;
                    ("running", n, r)
                } else {
                    suspended += 1;
                    ("suspended", n, r)
                }
            }
            Err(_) => ("unknown", 0, 0),
        };
        tenant.insert("status".into(), Value::String(state.into()));
        tenant.insert("pods_total".into(), Value::from(n));
        tenant.insert("pods_ready".into(), Value::from(r));
        instances.push(Value::Object(tenant));
    }
    Ok(Some(Object::from([
        (
            "total_namespaces".into(),
            Value::from(instances.len() as u64),
        ),
        ("running_instances".into(), Value::from(running)),
        ("suspended_instances".into(), Value::from(suspended)),
        ("total_pods".into(), Value::from(total)),
        ("healthy_pods".into(), Value::from(healthy)),
        ("unhealthy_pods".into(), Value::from(total - healthy)),
        ("instances".into(), Value::Array(instances)),
    ])))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    #[test]
    fn pages_are_consistent_and_readiness_requires_the_ready_condition() {
        for bad in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
            let worker = std::thread::spawn(move || {
                for step in 0..3 {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let mut b = [0];
                        socket.read_exact(&mut b).unwrap();
                        request.push(b[0]);
                    }
                    let request = String::from_utf8(request).unwrap();
                    let body = match step {
                        0 => {
                            assert!(request.starts_with("GET /api/v1/namespaces/test HTTP"));
                            r#"{"metadata":{"name":"test"}}"#.to_string()
                        }
                        1 => {
                            assert!(request.contains("/pods?limit=500 HTTP"));
                            r#"{"kind":"PodList","metadata":{"resourceVersion":"7","continue":"next+/="},"items":[{"metadata":{"namespace":"test","uid":"a"},"status":{"conditions":[{"type":"Ready","status":"True"}]}},{"metadata":{"namespace":"test","uid":"b"},"status":{"containerStatuses":[]}}]}"#.into()
                        }
                        _ => {
                            assert!(request.contains("continue=next%2B%2F%3D"));
                            format!(
                                r#"{{"kind":"PodList","metadata":{{"resourceVersion":"{}"}},"items":[{{"metadata":{{"namespace":"test","uid":"c","deletionTimestamp":"2026-01-01"}},"status":{{"conditions":[{{"type":"Ready","status":"True"}}]}}}}]}}"#,
                                if bad { "8" } else { "7" }
                            )
                        }
                    };
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            });
            let result = pod_counts(&client, "test", Instant::now() + Duration::from_secs(10));
            if bad {
                assert_eq!(result, Err(Error::Unavailable));
            } else {
                assert_eq!(result, Ok((3, 1)));
            }
            worker.join().unwrap();
            assert_eq!(
                pod_counts(&client, "../bad", Instant::now() + Duration::from_secs(1)),
                Err(Error::Unavailable)
            );
        }
    }
}
