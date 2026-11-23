//! Verified updates to directly assigned realm roles. Callers must serialize and
//! durably record mutation attempts; an error may follow a successful remote write.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    keycloak_admin::{Error, valid_realm},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
fn valid(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && s.len() <= 256 && !s.chars().any(char::is_control)
}
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn parse_role(v: Value) -> Result<(String, String), Error> {
    let Value::Object(o) = v else {
        return Err(Error::Invalid);
    };
    let (Some(Value::String(name)), Some(Value::String(id))) = (o.get("name"), o.get("id")) else {
        return Err(Error::Invalid);
    };
    if !valid(name) || !valid(id) || o.get("clientRole") != Some(&Value::Bool(false)) {
        return Err(Error::Invalid);
    }
    Ok((name.clone(), id.clone()))
}
fn read(client: &LocalClient, path: &str) -> Result<Value, Error> {
    let r = client.get_json(path).map_err(|_| Error::Unavailable)?;
    if r.status != 200 || r.body.len() > 2 * 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    json::parse(std::str::from_utf8(&r.body).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)
}
fn mappings(client: &LocalClient, path: &str) -> Result<BTreeMap<String, String>, Error> {
    let Value::Array(a) = read(client, path)? else {
        return Err(Error::Invalid);
    };
    if a.len() > 10000 {
        return Err(Error::Invalid);
    }
    let mut map = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for v in a {
        let (name, id) = parse_role(v)?;
        if !ids.insert(id.clone()) || map.insert(name, id).is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(map)
}
fn payload(map: &BTreeMap<String, String>) -> Vec<u8> {
    json::encode(&Value::Array(
        map.iter()
            .map(|(name, id)| {
                Value::Object(Object::from([
                    ("name".into(), Value::String(name.clone())),
                    ("id".into(), Value::String(id.clone())),
                ]))
            })
            .collect(),
    ))
    .into_bytes()
}
fn names(map: &BTreeMap<String, String>) -> Value {
    Value::Array(map.keys().cloned().map(Value::String).collect())
}
/// Preserves un-managed direct roles; never changes group/client/composite roles.
/// Every write is followed by a fresh read. Network errors are not retried.
pub fn assign(
    client: &LocalClient,
    realm: &str,
    user_id: &str,
    managed: &BTreeSet<String>,
    desired: &BTreeSet<String>,
    mut authorize: impl FnMut() -> Result<(), Error>,
) -> Result<Value, Error> {
    if !valid_realm(realm)
        || !valid(user_id)
        || managed.len() > 1024
        || !desired.is_subset(managed)
        || managed.iter().any(|s| !valid(s))
    {
        return Err(Error::Invalid);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut check = || {
        if Instant::now() >= deadline {
            return Err(Error::Unavailable);
        }
        authorize()
    };
    let path = format!(
        "/admin/realms/{realm}/users/{}/role-mappings/realm",
        encode(user_id)
    );
    check()?;
    let before = mappings(client, &path)?;
    let remove: BTreeMap<_, _> = before
        .iter()
        .filter(|(name, _)| managed.contains(*name) && !desired.contains(*name))
        .map(|(n, i)| (n.clone(), i.clone()))
        .collect();
    let mut add = BTreeMap::new();
    for name in desired.iter().filter(|name| !before.contains_key(*name)) {
        check()?;
        let (found, id) = parse_role(read(
            client,
            &format!("/admin/realms/{realm}/roles/{}", encode(name)),
        )?)?;
        if &found != name || before.values().any(|i| i == &id) || add.values().any(|i| i == &id) {
            return Err(Error::Invalid);
        }
        add.insert(found, id);
    }
    // Abort if another administrator changed the observed mappings during planning.
    if !add.is_empty() || !remove.is_empty() {
        check()?;
        if mappings(client, &path)? != before {
            return Err(Error::Unavailable);
        }
    }
    let mut expected = before.clone();
    if !remove.is_empty() {
        check()?;
        let _reply = client.delete_json(&path, &payload(&remove));
        for name in remove.keys() {
            expected.remove(name);
        }
        check()?;
        if mappings(client, &path)? != expected {
            return Err(Error::Unavailable);
        }
    }
    if !add.is_empty() {
        check()?;
        let _reply = client.post_json(&path, &payload(&add));
        expected.extend(add.clone());
        check()?;
        if mappings(client, &path)? != expected {
            return Err(Error::Unavailable);
        }
    }
    Ok(Value::Object(Object::from([
        ("assigned".into(), names(&add)),
        ("removed".into(), names(&remove)),
        ("current".into(), names(&expected)),
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verifies_writes_preserves_unmanaged_roles_and_stops_on_drift() {
        let before = r#"[{"id":"old-id","name":"viewer","clientRole":false},{"id":"extra-id","name":"external","clientRole":false}]"#;
        let after_delete = r#"[{"id":"extra-id","name":"external","clientRole":false}]"#;
        let final_roles = r#"[{"id":"extra-id","name":"external","clientRole":false},{"id":"new-id","name":"editor","clientRole":false}]"#;
        let role = r#"{"id":"new-id","name":"editor","clientRole":false}"#;
        for mode in [
            "success",
            "uncertain",
            "delete_failed",
            "post_failed",
            "drift",
            "wrong_role",
            "revoked",
        ] {
            let mapping = "/admin/realms/test/users/user%2Fid/role-mappings/realm";
            let mut steps = vec![
                ("GET", mapping, 200, before),
                (
                    "GET",
                    "/admin/realms/test/roles/editor",
                    200,
                    if mode == "wrong_role" {
                        r#"{"id":"new-id","name":"wrong","clientRole":false}"#
                    } else {
                        role
                    },
                ),
            ];
            if mode != "wrong_role" {
                steps.push((
                    "GET",
                    mapping,
                    200,
                    if mode == "drift" {
                        after_delete
                    } else {
                        before
                    },
                ));
                if mode != "drift" && mode != "revoked" {
                    steps.push((
                        "DELETE",
                        mapping,
                        if mode == "uncertain" { 500 } else { 204 },
                        "null",
                    ));
                    steps.push((
                        "GET",
                        mapping,
                        200,
                        if mode == "delete_failed" {
                            before
                        } else {
                            after_delete
                        },
                    ));
                    if mode != "delete_failed" {
                        steps.push((
                            "POST",
                            mapping,
                            if mode == "uncertain" { 500 } else { 204 },
                            "null",
                        ));
                        steps.push((
                            "GET",
                            mapping,
                            200,
                            if mode == "post_failed" {
                                after_delete
                            } else {
                                final_roles
                            },
                        ));
                    }
                }
            }
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
            let worker = std::thread::spawn(move || {
                for (method, path, status, body) in steps {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((s, _)) => break s,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(
                                    Instant::now() < deadline,
                                    "missing {method} {path}, mode {mode}"
                                );
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(e) => panic!("{e}"),
                        }
                    };
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let request =
                        crate::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
                    assert_eq!(request.method, method);
                    assert_eq!(request.target, path);
                    if method == "DELETE" || method == "POST" {
                        let expect = if method == "DELETE" {
                            r#"[{"name":"viewer","id":"old-id"}]"#
                        } else {
                            r#"[{"name":"editor","id":"new-id"}]"#
                        };
                        assert_eq!(
                            json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap(),
                            json::parse(expect).unwrap()
                        );
                    }
                    crate::http::write_response(
                        &mut socket,
                        &crate::http::Response::json(status, &json::parse(body).unwrap()),
                        false,
                    )
                    .unwrap();
                }
            });
            let mut checks = 0;
            let result = assign(
                &client,
                "test",
                "user/id",
                &BTreeSet::from(["viewer".into(), "editor".into()]),
                &BTreeSet::from(["editor".into()]),
                || {
                    checks += 1;
                    if mode == "revoked" && checks == 4 {
                        Err(Error::Forbidden)
                    } else {
                        Ok(())
                    }
                },
            );
            if matches!(mode, "success" | "uncertain") {
                assert_eq!(result.unwrap(),json::parse(r#"{"assigned":["editor"],"removed":["viewer"],"current":["editor","external"]}"#).unwrap());
                assert_eq!(checks, 7);
            } else {
                assert!(result.is_err(), "{mode}");
            }
            worker.join().unwrap();
        }
    }
    #[test]
    fn already_assigned_roles_do_not_issue_writes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let request = crate::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
            assert_eq!(request.method, "GET");
            let value =
                json::parse(r#"[{"name":"viewer","id":"viewer-id","clientRole":false}]"#).unwrap();
            crate::http::write_response(
                &mut socket,
                &crate::http::Response::json(200, &value),
                false,
            )
            .unwrap();
        });
        let managed = BTreeSet::from(["viewer".into()]);
        let mut checks = 0;
        let result = assign(&client, "test", "user", &managed, &managed, || {
            checks += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(checks, 1);
        assert_eq!(
            result,
            json::parse(r#"{"assigned":[],"removed":[],"current":["viewer"]}"#).unwrap()
        );
        worker.join().unwrap();
    }
    #[test]
    fn refuses_out_of_policy_assignments_before_network() {
        let client =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(5)).unwrap();
        assert_eq!(
            assign(
                &client,
                "test",
                "user",
                &BTreeSet::new(),
                &BTreeSet::from(["admin".into()]),
                || panic!("invalid input passed")
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            assign(
                &client,
                "test",
                "user",
                &BTreeSet::new(),
                &BTreeSet::new(),
                || Err(Error::Forbidden)
            ),
            Err(Error::Forbidden)
        );
    }
}
