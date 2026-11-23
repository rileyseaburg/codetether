//! Bounded native Keycloak Admin REST reads through an authenticated local gateway.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unavailable,
    Forbidden,
}
pub fn valid_realm(realm: &str) -> bool {
    !realm.is_empty()
        && realm.len() <= 256
        && realm != "."
        && realm != ".."
        && realm
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
pub fn roles(
    client: &LocalClient,
    realm: &str,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<BTreeSet<String>, Error> {
    if !valid_realm(realm) {
        return Err(Error::Invalid);
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut names = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for first in (0..10000).step_by(200) {
        if Instant::now() >= deadline {
            return Err(Error::Unavailable);
        }
        check()?;
        let reply = client
            .get_json(&format!(
                "/admin/realms/{realm}/roles?first={first}&max=200&briefRepresentation=true"
            ))
            .map_err(|_| Error::Unavailable)?;
        if reply.status != 200 || reply.body.len() > 1024 * 1024 {
            return Err(Error::Unavailable);
        }
        let Value::Array(page) =
            json::parse(std::str::from_utf8(&reply.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if page.len() > 200 {
            return Err(Error::Invalid);
        }
        for role in &page {
            let Value::Object(role) = role else {
                return Err(Error::Invalid);
            };
            let Some(Value::String(name)) = role.get("name") else {
                return Err(Error::Invalid);
            };
            let Some(Value::String(id)) = role.get("id") else {
                return Err(Error::Invalid);
            };
            if name.is_empty()
                || name.len() > 256
                || name.chars().any(char::is_control)
                || id.is_empty()
                || id.len() > 256
                || !names.insert(name.clone())
                || !ids.insert(id.clone())
                || role.get("clientRole") == Some(&Value::Bool(true))
            {
                return Err(Error::Invalid);
            }
        }
        if page.len() < 200 {
            return Ok(names);
        }
    }
    Err(Error::Invalid)
}
/// Create missing realm roles, reconciling every attempted write by exact name.
pub fn ensure_roles(
    client: &LocalClient,
    realm: &str,
    desired: &BTreeSet<String>,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<Value, Error> {
    if desired.len() > 1024
        || desired.iter().any(|name| {
            name.is_empty()
                || name == "."
                || name == ".."
                || name.len() > 256
                || name.chars().any(char::is_control)
        })
    {
        return Err(Error::Invalid);
    }
    let existing = roles(client, realm, &mut check)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut found = Vec::new();
    let mut created = Vec::new();
    let mut failed = Object::new();
    for name in desired {
        if existing.contains(name) {
            found.push(Value::String(name.clone()));
            continue;
        }
        if Instant::now() >= deadline {
            failed.insert(name.clone(), Value::String("sync_deadline_exceeded".into()));
            continue;
        }
        check()?;
        let body = Value::Object(Object::from([
            ("name".into(), Value::String(name.clone())),
            (
                "description".into(),
                Value::String(format!("OPA RBAC role: {name}")),
            ),
        ]));
        let reply = client.post_json(
            &format!("/admin/realms/{realm}/roles"),
            json::encode(&body).as_bytes(),
        );
        check()?;
        let encoded: String = name
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let verified = client.get_json(&format!("/admin/realms/{realm}/roles/{encoded}"))
            .ok().filter(|r| r.status == 200 && r.body.len() <= 1024 * 1024)
            .and_then(|r| String::from_utf8(r.body).ok())
            .and_then(|s| json::parse(&s).ok())
            .is_some_and(|v| match v {
                Value::Object(role) => role.get("name") == Some(&Value::String(name.clone()))
                    && matches!(role.get("id"), Some(Value::String(id)) if !id.is_empty() && id.len() <= 256)
                    && role.get("clientRole") == Some(&Value::Bool(false)),
                _ => false,
            });
        if verified {
            if reply.is_ok_and(|r| r.status == 201) {
                created.push(Value::String(name.clone()));
            } else {
                found.push(Value::String(name.clone()));
            }
        } else {
            failed.insert(
                name.clone(),
                Value::String("role_creation_not_confirmed".into()),
            );
        }
    }
    Ok(Value::Object(Object::from([
        ("realm_name".into(), Value::String(realm.into())),
        ("created".into(), Value::Array(created)),
        ("existing".into(), Value::Array(found)),
        ("failed".into(), Value::Object(failed)),
    ])))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufReader, net::TcpListener};
    #[test]
    fn creation_is_verified_and_uncertain_writes_are_reconciled() {
        for status in [201, 409, 500] {
            for valid in [true, false] {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                listener.set_nonblocking(true).unwrap();
                let client =
                    LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                        .unwrap();
                let worker = std::thread::spawn(move || {
                    for step in 0..3 {
                        let deadline = Instant::now() + Duration::from_secs(5);
                        let mut socket = loop {
                            match listener.accept() {
                                Ok((s, _)) => break s,
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    assert!(Instant::now() < deadline);
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                                Err(e) => panic!("{e}"),
                            }
                        };
                        socket
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let request =
                            crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                        let (code, body) = match step {
                            0 => {
                                assert_eq!(request.method, "GET");
                                (200, "[]")
                            }
                            1 => {
                                assert_eq!(request.method, "POST");
                                assert_eq!(request.target, "/admin/realms/test/roles");
                                assert!(
                                    String::from_utf8(request.body)
                                        .unwrap()
                                        .contains("new/role")
                                );
                                (status, "{}")
                            }
                            _ => {
                                assert_eq!(request.target, "/admin/realms/test/roles/new%2Frole");
                                (
                                    200,
                                    if valid {
                                        r#"{"name":"new/role","id":"id","clientRole":false}"#
                                    } else {
                                        r#"{"name":"wrong","id":"id","clientRole":false}"#
                                    },
                                )
                            }
                        };
                        crate::http::write_response(
                            &mut socket,
                            &crate::http::Response::json(code, &json::parse(body).unwrap()),
                            false,
                        )
                        .unwrap();
                    }
                });
                let mut checks = 0;
                let result = ensure_roles(
                    &client,
                    "test",
                    &BTreeSet::from(["new/role".into()]),
                    || {
                        checks += 1;
                        Ok(())
                    },
                )
                .unwrap();
                assert_eq!(checks, 3);
                let Value::Object(result) = result else {
                    panic!()
                };
                let field = if !valid {
                    "failed"
                } else if status == 201 {
                    "created"
                } else {
                    "existing"
                };
                assert!(json::encode(result.get(field).unwrap()).contains("new/role"));
                worker.join().unwrap();
            }
        }
        let client =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(10)).unwrap();
        assert_eq!(
            ensure_roles(&client, "test", &BTreeSet::new(), || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
    }
    #[test]
    fn paginates_and_rejects_repeated_pages() {
        for repeat in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                .unwrap()
                .with_bearer("gateway")
                .unwrap();
            let worker = std::thread::spawn(move || {
                for first in [0, 200] {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let request = crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                    assert_eq!(
                        request.target,
                        format!(
                            "/admin/realms/test/roles?first={first}&max=200&briefRepresentation=true"
                        )
                    );
                    assert_eq!(
                        request.header_values("authorization").next(),
                        Some(b"Bearer gateway".as_slice())
                    );
                    let count = if first == 0 || repeat { 200 } else { 1 };
                    let start = if repeat { 0 } else { first };
                    let roles = (start..start + count)
                        .map(|i| {
                            json::parse(&format!(
                                r#"{{"id":"id-{i}","name":"role-{i}","clientRole":false}}"#
                            ))
                            .unwrap()
                        })
                        .collect();
                    crate::http::write_response(
                        &mut socket,
                        &crate::http::Response::json(200, &Value::Array(roles)),
                        false,
                    )
                    .unwrap();
                }
            });
            let result = roles(&client, "test", || Ok(()));
            if repeat {
                assert_eq!(result, Err(Error::Invalid));
            } else {
                assert_eq!(result.unwrap().len(), 201);
            }
            worker.join().unwrap();
        }
    }
}
