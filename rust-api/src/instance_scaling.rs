//! Bounded apps/v1 deployment scaling through a trusted Kubernetes gateway.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
}
#[derive(Clone, Copy)]
pub enum Action {
    Suspend,
    Scale(Plan),
}
#[derive(Clone, Copy)]
pub enum Plan {
    Free,
    Pro,
    Agency,
    Enterprise,
}
impl Plan {
    pub(crate) fn resources(self) -> (u64, &'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Free => (1, "50m", "200m", "64Mi", "256Mi"),
            Self::Pro => (1, "100m", "500m", "128Mi", "512Mi"),
            Self::Agency => (2, "250m", "1000m", "256Mi", "1Gi"),
            Self::Enterprise => (3, "500m", "2000m", "512Mi", "2Gi"),
        }
    }
}
fn object(v: &Value) -> Result<&Object, Error> {
    if let Value::Object(o) = v {
        Ok(o)
    } else {
        Err(Error::Invalid)
    }
}
fn child<'a>(o: &'a Object, k: &str) -> Result<&'a Object, Error> {
    object(o.get(k).ok_or(Error::Invalid)?)
}
fn string<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 4096 => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn name(s: &str, max: usize) -> bool {
    s.len() <= max
        && s.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && part.as_bytes()[0] != b'-'
                && part.as_bytes()[part.len() - 1] != b'-'
        })
}
fn encode(s: &str) -> String {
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
fn body(bytes: &[u8]) -> Result<Object, Error> {
    if bytes.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let Value::Object(o) = json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    Ok(o)
}
fn container(o: &Object) -> Result<&Object, Error> {
    let pod = child(child(child(o, "spec")?, "template")?, "spec")?;
    let Some(Value::Array(containers)) = pod.get("containers") else {
        return Err(Error::Invalid);
    };
    let mut found = None;
    for c in containers {
        let c = object(c)?;
        if string(c, "name")? == "a2a-server" {
            if found.is_some() {
                return Err(Error::Invalid);
            }
            found = Some(c);
        }
    }
    found.ok_or(Error::Invalid)
}
fn desired(action: Action, version: &str) -> Value {
    let mut spec = Object::new();
    let replicas = match action {
        Action::Suspend => 0,
        Action::Scale(plan) => plan.resources().0,
    };
    spec.insert("replicas".into(), Value::from(replicas));
    if let Action::Scale(plan) = action {
        let (_, cpu_request, cpu_limit, memory_request, memory_limit) = plan.resources();
        let resources=json::parse(&format!(r#"{{"requests":{{"cpu":"{cpu_request}","memory":"{memory_request}"}},"limits":{{"cpu":"{cpu_limit}","memory":"{memory_limit}"}}}}"#)).expect("static quantities");
        let mut c = Object::new();
        c.insert("name".into(), Value::String("a2a-server".into()));
        c.insert("resources".into(), resources);
        let mut pod = Object::new();
        pod.insert("containers".into(), Value::Array(vec![Value::Object(c)]));
        let mut template = Object::new();
        template.insert("spec".into(), Value::Object(pod));
        spec.insert("template".into(), Value::Object(template));
    }
    let mut metadata = Object::new();
    metadata.insert("resourceVersion".into(), Value::String(version.into()));
    let mut patch = Object::new();
    patch.insert("metadata".into(), Value::Object(metadata));
    patch.insert("spec".into(), Value::Object(spec));
    Value::Object(patch)
}
pub(crate) fn quantity_matches(actual: &str, expected: &str) -> bool {
    actual == expected
        || expected
            .strip_suffix('m')
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| n % 1000 == 0 && actual == (n / 1000).to_string())
}
fn confirmed(o: &Object, action: Action) -> Result<(), Error> {
    let replicas = match action {
        Action::Suspend => 0,
        Action::Scale(p) => p.resources().0,
    };
    if child(o, "spec")?.get("replicas") != Some(&Value::from(replicas)) {
        return Err(Error::Unavailable);
    }
    if let Action::Scale(plan) = action {
        let (_, cr, cl, mr, ml) = plan.resources();
        let resources = child(container(o)?, "resources")?;
        for (section, cpu, memory) in [("requests", cr, mr), ("limits", cl, ml)] {
            let r = child(resources, section)?;
            if !quantity_matches(string(r, "cpu")?, cpu) || string(r, "memory")? != memory {
                return Err(Error::Unavailable);
            }
        }
    }
    Ok(())
}
/// Lists all bounded pages before changing any deployments. Unknown or partial
/// outcomes return an error; retry re-lists current resourceVersions. Requests
/// set desired state and never delete resources. Caller owns tenant authorization.
pub fn apply(client: &LocalClient, namespace: &str, action: Action) -> Result<usize, Error> {
    apply_checked(client, namespace, action, || Ok(()))
}
/// Revalidate caller authorization and target ownership before every request.
pub fn apply_checked(
    client: &LocalClient,
    namespace: &str,
    action: Action,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<usize, Error> {
    if !name(namespace, 63) || namespace.contains('.') {
        return Err(Error::Invalid);
    }
    let base = format!("/apis/apps/v1/namespaces/{namespace}/deployments");
    let mut token = String::new();
    let mut tokens = std::collections::BTreeSet::new();
    let mut names = std::collections::BTreeSet::new();
    let mut deployments = vec![];
    loop {
        if tokens.len() >= 100 {
            return Err(Error::Invalid);
        }
        let path = format!(
            "{base}?limit=100{}",
            if token.is_empty() {
                String::new()
            } else {
                format!("&continue={}", encode(&token))
            }
        );
        check()?;
        let response = client.get_json(&path).map_err(|_| Error::Unavailable)?;
        if response.status == 404 && token.is_empty() && matches!(action, Action::Suspend) {
            return Ok(0);
        }
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let page = body(&response.body)?;
        if string(&page, "kind")? != "DeploymentList" || string(&page, "apiVersion")? != "apps/v1" {
            return Err(Error::Invalid);
        }
        let Some(Value::Array(items)) = page.get("items") else {
            return Err(Error::Invalid);
        };
        for item in items {
            let deployment = object(item)?;
            let metadata = child(deployment, "metadata")?;
            let n = string(metadata, "name")?;
            let uid = string(metadata, "uid")?;
            let rv = string(metadata, "resourceVersion")?;
            if !name(n, 253)
                || string(metadata, "namespace")? != namespace
                || !names.insert(n.to_owned())
                || deployments.len() >= 10000
            {
                return Err(Error::Invalid);
            }
            if matches!(action, Action::Scale(_)) {
                container(deployment)?;
            }
            deployments.push((n.to_owned(), uid.to_owned(), rv.to_owned()));
        }
        token = match child(&page, "metadata")?.get("continue") {
            None => String::new(),
            Some(Value::String(s)) if s.len() <= 4096 => s.clone(),
            _ => return Err(Error::Invalid),
        };
        if token.is_empty() {
            break;
        }
        if !tokens.insert(token.clone()) {
            return Err(Error::Invalid);
        }
    }
    for (n, uid, rv) in &deployments {
        let patch = json::encode(&desired(action, rv));
        check()?;
        let response = client
            .strategic_patch_json(&format!("{base}/{n}"), patch.as_bytes())
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let deployment = body(&response.body)?;
        let metadata = child(&deployment, "metadata")?;
        if string(metadata, "name")? != n
            || string(metadata, "namespace")? != namespace
            || string(metadata, "uid")? != uid
        {
            return Err(Error::Unavailable);
        }
        confirmed(&deployment, action)?;
    }
    Ok(deployments.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufReader, net::TcpListener, time::Duration};
    fn deployment(name: &str) -> Value {
        json::parse(&format!(r#"{{"metadata":{{"name":"{name}","namespace":"tenant-test","uid":"uid-{name}","resourceVersion":"123"}},"spec":{{"replicas":1,"template":{{"spec":{{"containers":[{{"name":"a2a-server","image":"keep-me"}},{{"name":"sidecar","image":"also-keep"}}]}}}}}}}}"#)).unwrap()
    }
    fn reply(stream: &mut std::net::TcpStream, status: u16, value: &Value) {
        crate::http::write_response(stream, &crate::http::Response::json(status, value), false)
            .unwrap();
    }
    #[test]
    fn paginates_and_sends_keyed_conditional_patches() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
            .unwrap()
            .with_bearer("cluster-gateway")
            .unwrap();
        let server = std::thread::spawn(move || {
            for i in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let req = crate::http::read_request(&mut BufReader::new(&stream)).unwrap();
                assert_eq!(
                    req.header_values("authorization").next(),
                    Some(b"Bearer cluster-gateway".as_slice())
                );
                if i < 2 {
                    assert_eq!(req.method, "GET");
                    assert_eq!(
                        req.target,
                        if i == 0 {
                            "/apis/apps/v1/namespaces/tenant-test/deployments?limit=100"
                        } else {
                            "/apis/apps/v1/namespaces/tenant-test/deployments?limit=100&continue=a%2Fb%2B%3D"
                        }
                    );
                    let mut page = Object::new();
                    page.insert("kind".into(), Value::String("DeploymentList".into()));
                    page.insert("apiVersion".into(), Value::String("apps/v1".into()));
                    page.insert(
                        "items".into(),
                        Value::Array(vec![deployment(if i == 0 { "first" } else { "second" })]),
                    );
                    let mut metadata = Object::new();
                    metadata.insert(
                        "continue".into(),
                        Value::String(if i == 0 { "a/b+=" } else { "" }.into()),
                    );
                    page.insert("metadata".into(), Value::Object(metadata));
                    reply(&mut stream, 200, &Value::Object(page));
                } else {
                    let n = if i == 2 { "first" } else { "second" };
                    assert_eq!(req.method, "PATCH");
                    assert_eq!(
                        req.target,
                        format!("/apis/apps/v1/namespaces/tenant-test/deployments/{n}")
                    );
                    assert_eq!(
                        req.header_values("content-type").next(),
                        Some(b"application/strategic-merge-patch+json".as_slice())
                    );
                    let Value::Object(mut patch) =
                        json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(
                        string(child(&patch, "metadata").unwrap(), "resourceVersion"),
                        Ok("123")
                    );
                    assert_eq!(
                        child(&patch, "spec").unwrap().get("replicas"),
                        Some(&Value::from(3_u64))
                    );
                    let c = container(&patch).unwrap();
                    assert!(!c.contains_key("image"));
                    assert_eq!(
                        string(
                            child(child(c, "resources").unwrap(), "limits").unwrap(),
                            "cpu"
                        ),
                        Ok("2000m")
                    );
                    let Value::Object(original) = deployment(n) else {
                        panic!()
                    };
                    patch.insert("metadata".into(), original.get("metadata").unwrap().clone());
                    reply(&mut stream, 200, &Value::Object(patch));
                }
            }
        });
        let mut checks = 0;
        assert_eq!(
            apply_checked(
                &client,
                "tenant-test",
                Action::Scale(Plan::Enterprise),
                || {
                    checks += 1;
                    Ok(())
                }
            ),
            Ok(2)
        );
        assert_eq!(checks, 4);
        server.join().unwrap();
    }
    #[test]
    fn validates_scope_and_missing_namespace_suspension() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        assert_eq!(
            apply(&client, "../default", Action::Suspend),
            Err(Error::Invalid)
        );
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let _ = crate::http::read_request(&mut BufReader::new(&s)).unwrap();
            reply(&mut s, 404, &Value::Null);
        });
        assert_eq!(apply(&client, "tenant-test", Action::Suspend), Ok(0));
        server.join().unwrap();
        assert!(quantity_matches("2", "2000m"));
        assert!(!quantity_matches("2", "200m"));
        assert_eq!(Plan::Free.resources(), (1, "50m", "200m", "64Mi", "256Mi"));
        assert_eq!(Plan::Pro.resources(), (1, "100m", "500m", "128Mi", "512Mi"));
        assert_eq!(
            Plan::Agency.resources(),
            (2, "250m", "1000m", "256Mi", "1Gi")
        );
    }
}
