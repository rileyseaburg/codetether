//! Service-account convergence through the authenticated local Kubernetes gateway.
use super::{Request, Workload};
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
}
fn object(v: &Value) -> Result<&Object, Error> {
    match v {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Invalid),
    }
}
fn string<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(Error::Invalid),
    }
}
fn child<'a>(o: &'a Object, k: &str) -> Result<&'a Object, Error> {
    object(o.get(k).ok_or(Error::Invalid)?)
}
fn parse(bytes: &[u8]) -> Result<Value, Error> {
    if bytes.len() > 1024 * 1024 {
        return Err(Error::Invalid);
    }
    json::parse(std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?).map_err(|_| Error::Invalid)
}
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}
struct Account {
    uid: String,
    version: String,
    managed: bool,
}
fn inspect(value: &Value, w: &Workload, r: &Request) -> Result<Account, Error> {
    let o = object(value)?;
    if string(o, "kind")? != "ServiceAccount" || string(o, "apiVersion")? != "v1" {
        return Err(Error::Invalid);
    }
    let m = child(o, "metadata")?;
    if string(m, "name")? != w.service_account
        || string(m, "namespace")? != w.namespace
        || !matches!(m.get("deletionTimestamp"), None | Some(Value::Null))
    {
        return Err(Error::Conflict);
    }
    let a = child(m, "annotations").map_err(|_| Error::Conflict)?;
    if a.get("codetether.io/persona-id") != Some(&Value::String(r.persona_id.clone()))
        || a.get("codetether.io/provisioning-id") != Some(&Value::String(r.provisioning_id.clone()))
    {
        return Err(Error::Conflict);
    }
    let managed = child(m, "labels").ok().is_some_and(|l| {
        l.get("app.kubernetes.io/managed-by") == Some(&Value::String("codetether".into()))
    });
    Ok(Account {
        uid: string(m, "uid")?.into(),
        version: string(m, "resourceVersion")?.into(),
        managed,
    })
}
fn missing(value: &Value, name: &str) -> bool {
    let Ok(o) = object(value) else { return false };
    let Ok(d) = child(o, "details") else {
        return false;
    };
    o.get("kind") == Some(&Value::String("Status".into()))
        && o.get("reason") == Some(&Value::String("NotFound".into()))
        && d.get("name") == Some(&Value::String(name.into()))
        && d.get("kind") == Some(&Value::String("serviceaccounts".into()))
}
/// Returns the verified object UID for the caller's durable provisioning receipt.
/// An error can follow an accepted write; callers must retain their operation.
pub fn ensure(
    client: &LocalClient,
    w: &Workload,
    r: &Request,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<String, Error> {
    if !label(&w.namespace) || !label(&w.service_account) {
        return Err(Error::Invalid);
    }
    let collection = format!("/api/v1/namespaces/{}/serviceaccounts", w.namespace);
    let path = format!("{collection}/{}", w.service_account);
    check()?;
    let response = client.get_json(&path).map_err(|_| Error::Unavailable)?;
    let value = parse(&response.body)?;
    let prior = match response.status {
        200 => Some(inspect(&value, w, r)?),
        404 if missing(&value, &w.service_account) => None,
        _ => return Err(Error::Unavailable),
    };
    if let Some(a) = &prior
        && a.managed
    {
        return Ok(a.uid.clone());
    }
    let mut metadata = Object::from([
        ("name".into(), Value::String(w.service_account.clone())),
        ("namespace".into(), Value::String(w.namespace.clone())),
        (
            "labels".into(),
            Value::Object(Object::from([(
                "app.kubernetes.io/managed-by".into(),
                Value::String("codetether".into()),
            )])),
        ),
        (
            "annotations".into(),
            Value::Object(Object::from([
                (
                    "codetether.io/persona-id".into(),
                    Value::String(r.persona_id.clone()),
                ),
                (
                    "codetether.io/provisioning-id".into(),
                    Value::String(r.provisioning_id.clone()),
                ),
            ])),
        ),
    ]);
    if let Some(a) = &prior {
        metadata.insert("uid".into(), Value::String(a.uid.clone()));
        metadata.insert("resourceVersion".into(), Value::String(a.version.clone()));
    }
    let body = json::encode(&Value::Object(Object::from([
        ("apiVersion".into(), Value::String("v1".into())),
        ("kind".into(), Value::String("ServiceAccount".into())),
        ("metadata".into(), Value::Object(metadata)),
    ])));
    check()?;
    // Verify even after conflicts/timeouts: do not blindly repeat a create or patch.
    let _written = if prior.is_some() {
        client.merge_patch_json(&path, body.as_bytes())
    } else {
        client.post_json(&collection, body.as_bytes())
    };
    check()?;
    let response = client.get_json(&path).map_err(|_| Error::Unavailable)?;
    if response.status != 200 {
        return Err(Error::Unavailable);
    }
    let after = inspect(&parse(&response.body)?, w, r)?;
    if !after.managed || prior.as_ref().is_some_and(|p| p.uid != after.uid) {
        return Err(Error::Conflict);
    }
    Ok(after.uid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::BufReader,
        net::TcpListener,
        time::{Duration, Instant},
    };
    fn request() -> Request {
        Request {
            provisioning_id: "hire-42".into(),
            persona_id: "manager".into(),
            display_name: "Manager".into(),
            realm_name: "realm".into(),
            realm_roles: vec!["viewer".into()],
            groups: vec!["engineering".into()],
        }
    }
    fn account(w: &Workload, r: &Request, uid: &str, managed: bool) -> Value {
        Value::Object(Object::from([
            ("kind".into(), Value::String("ServiceAccount".into())),
            ("apiVersion".into(), Value::String("v1".into())),
            (
                "metadata".into(),
                Value::Object(Object::from([
                    ("name".into(), Value::String(w.service_account.clone())),
                    ("namespace".into(), Value::String(w.namespace.clone())),
                    ("uid".into(), Value::String(uid.into())),
                    ("resourceVersion".into(), Value::String("7".into())),
                    (
                        "labels".into(),
                        Value::Object(Object::from([(
                            "app.kubernetes.io/managed-by".into(),
                            Value::String(if managed { "codetether" } else { "other" }.into()),
                        )])),
                    ),
                    (
                        "annotations".into(),
                        Value::Object(Object::from([
                            (
                                "codetether.io/persona-id".into(),
                                Value::String(r.persona_id.clone()),
                            ),
                            (
                                "codetether.io/provisioning-id".into(),
                                Value::String(r.provisioning_id.clone()),
                            ),
                        ])),
                    ),
                ])),
            ),
        ]))
    }
    #[test]
    fn convergence_is_verified_and_owned() {
        for mode in [
            "create",
            "patch",
            "uncertain",
            "foreign",
            "replacement",
            "noop",
            "proxy404",
            "unconfirmed",
            "revoked",
        ] {
            let r = request();
            let w = r.workload("a2a-server", "codetether.run").unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
            std::thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let steps = if matches!(mode, "foreign" | "noop" | "proxy404" | "revoked") {
                        1
                    } else {
                        3
                    };
                    for step in 0..steps {
                        let deadline = Instant::now() + Duration::from_secs(5);
                        let mut socket = loop {
                            match listener.accept() {
                                Ok((s, _)) => break s,
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    assert!(
                                        Instant::now() < deadline,
                                        "missing step {step} for {mode}"
                                    );
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                                Err(e) => panic!("{e}"),
                            }
                        };
                        socket
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let req = crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                        let path = format!(
                            "/api/v1/namespaces/{}/serviceaccounts/{}",
                            w.namespace, w.service_account
                        );
                        let (status, value) = match step {
                            0 => {
                                assert_eq!(req.method, "GET");
                                assert_eq!(req.target, path);
                                if mode == "proxy404" {
                                    (404, Value::Object(Object::new()))
                                } else if mode == "create" {
                                    (
                                        404,
                                        Value::Object(Object::from([
                                            ("kind".into(), Value::String("Status".into())),
                                            ("reason".into(), Value::String("NotFound".into())),
                                            (
                                                "details".into(),
                                                Value::Object(Object::from([
                                                    (
                                                        "name".into(),
                                                        Value::String(w.service_account.clone()),
                                                    ),
                                                    (
                                                        "kind".into(),
                                                        Value::String("serviceaccounts".into()),
                                                    ),
                                                ])),
                                            ),
                                        ])),
                                    )
                                } else {
                                    let mut owner = request();
                                    if mode == "foreign" {
                                        owner.provisioning_id = "someone-else".into();
                                    }
                                    (200, account(&w, &owner, "uid-1", mode == "noop"))
                                }
                            }
                            1 => {
                                let Value::Object(body) =
                                    json::parse(std::str::from_utf8(&req.body).unwrap()).unwrap()
                                else {
                                    panic!()
                                };
                                let m = child(&body, "metadata").unwrap();
                                assert!(!body.contains_key("secrets"));
                                assert!(!body.contains_key("automountServiceAccountToken"));
                                if mode == "create" {
                                    assert_eq!(req.method, "POST");
                                    assert_eq!(
                                        req.target,
                                        format!(
                                            "/api/v1/namespaces/{}/serviceaccounts",
                                            w.namespace
                                        )
                                    );
                                    assert!(!m.contains_key("uid"));
                                } else {
                                    assert_eq!(req.method, "PATCH");
                                    assert_eq!(req.target, path);
                                    assert_eq!(string(m, "uid").unwrap(), "uid-1");
                                    assert_eq!(string(m, "resourceVersion").unwrap(), "7");
                                    assert_eq!(
                                        req.header_values("content-type").next(),
                                        Some(b"application/merge-patch+json".as_slice())
                                    );
                                }
                                (
                                    if mode == "uncertain" { 500 } else { 200 },
                                    Value::Object(Object::new()),
                                )
                            }
                            _ => {
                                assert_eq!(req.method, "GET");
                                assert_eq!(req.target, path);
                                (
                                    200,
                                    account(
                                        &w,
                                        &r,
                                        if mode == "replacement" {
                                            "uid-2"
                                        } else {
                                            "uid-1"
                                        },
                                        mode != "unconfirmed",
                                    ),
                                )
                            }
                        };
                        crate::http::write_response(
                            &mut socket,
                            &crate::http::Response::json(status, &value),
                            false,
                        )
                        .unwrap();
                    }
                });
                let mut checks = 0;
                let result = ensure(&client, &w, &r, || {
                    checks += 1;
                    if mode == "revoked" && checks == 2 {
                        Err(Error::Forbidden)
                    } else {
                        Ok(())
                    }
                });
                if matches!(mode, "create" | "patch" | "uncertain" | "noop") {
                    assert_eq!(result, Ok("uid-1".into()), "{mode}");
                } else {
                    assert!(result.is_err(), "{mode}");
                }
                server.join().unwrap();
            });
        }
    }
    #[test]
    fn unmarked_and_terminating_accounts_are_not_adopted() {
        let r = request();
        let w = r.workload("a2a-server", "codetether.run").unwrap();
        for field in ["annotations", "deletionTimestamp"] {
            let Value::Object(mut value) = account(&w, &r, "uid-1", true) else {
                panic!()
            };
            let Value::Object(mut metadata) = value.get("metadata").unwrap().clone() else {
                panic!()
            };
            if field == "annotations" {
                metadata.remove(field);
            } else {
                metadata.insert(field.into(), Value::String("2026-11-23T00:00:00Z".into()));
            }
            value.insert("metadata".into(), Value::Object(metadata));
            assert!(matches!(
                inspect(&Value::Object(value), &w, &r),
                Err(Error::Conflict)
            ));
        }
    }
    #[test]
    fn rejects_paths_before_network() {
        let r = request();
        let mut w = r.workload("a2a-server", "codetether.run").unwrap();
        w.namespace = "../other".into();
        let client =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(1)).unwrap();
        assert_eq!(
            ensure(&client, &w, &r, || panic!("invalid path passed")),
            Err(Error::Invalid)
        );
    }
}
