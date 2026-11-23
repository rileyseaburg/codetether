//! Exact top-level group projection for owned workload subjects.
use super::keycloak_client::{Error, encode};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    keycloak_admin::valid_realm,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
fn string<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(Error::Invalid),
    }
}
// IDs, not display names, distinguish nested groups with identical names.
fn list(
    client: &LocalClient,
    path: &str,
    top: bool,
    check: &mut impl FnMut() -> Result<(), Error>,
) -> Result<BTreeMap<String, String>, Error> {
    let mut result = BTreeMap::new();
    let mut paths = BTreeSet::new();
    for first in (0..10000).step_by(200) {
        check()?;
        let r = client
            .get_json(&format!(
                "{path}?first={first}&max=200&briefRepresentation=false"
            ))
            .map_err(|_| Error::Unavailable)?;
        if r.status != 200 || r.body.len() > 1024 * 1024 {
            return Err(Error::Unavailable);
        }
        let Value::Array(a) =
            json::parse(std::str::from_utf8(&r.body).map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Invalid);
        };
        if a.len() > 200 {
            return Err(Error::Invalid);
        }
        let count = a.len();
        for v in a {
            let Value::Object(o) = v else {
                return Err(Error::Invalid);
            };
            let id = string(&o, "id")?;
            let name = string(&o, "name")?;
            let path = string(&o, "path")?;
            if id.len() > 256
                || matches!(id, "." | "..")
                || !path.starts_with('/')
                || (top && path != format!("/{name}"))
                || result.insert(id.into(), path.into()).is_some()
                || !paths.insert(path.to_string())
            {
                return Err(Error::Conflict);
            }
        }
        if count < 200 {
            return Ok(result);
        }
    }
    Err(Error::Invalid)
}
/// Caller must prove subject ownership, authorize, and durably record the attempt.
/// Removes undesired memberships, including nested groups; group objects persist.
pub fn ensure(
    client: &LocalClient,
    realm: &str,
    subject: &str,
    groups: &[String],
    mut authorize: impl FnMut() -> Result<(), Error>,
) -> Result<(), Error> {
    if !valid_realm(realm)
        || subject.is_empty()
        || subject.len() > 256
        || matches!(subject, "." | "..")
        || subject.chars().any(char::is_control)
        || groups.is_empty()
        || groups.len() > 1024
        || groups.iter().any(|g| {
            g.is_empty()
                || g.len() > 63
                || !g.as_bytes()[0].is_ascii_alphanumeric()
                || !g
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        })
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
    let base = format!("/admin/realms/{realm}/groups");
    let membership = format!("/admin/realms/{realm}/users/{}/groups", encode(subject));
    let mut catalog = list(client, &base, true, &mut check)?;
    let mut desired = BTreeMap::new();
    for name in groups.iter().collect::<BTreeSet<_>>() {
        let path = format!("/{name}");
        if !catalog.values().any(|p| p == &path) {
            check()?;
            let _created = client.post_json(
                &base,
                json::encode(&Value::Object(Object::from([(
                    "name".into(),
                    Value::String(name.clone()),
                )])))
                .as_bytes(),
            );
            catalog = list(client, &base, true, &mut check)?;
        }
        let id = catalog
            .iter()
            .find(|(_, p)| *p == &path)
            .map(|(id, _)| id)
            .ok_or(Error::Unavailable)?;
        desired.insert(id.clone(), path);
    }
    let mut current = list(client, &membership, false, &mut check)?;
    if current == desired {
        return Ok(());
    }
    if list(client, &membership, false, &mut check)? != current {
        return Err(Error::Conflict);
    }
    let removals: Vec<_> = current
        .keys()
        .filter(|id| !desired.contains_key(*id))
        .cloned()
        .collect();
    for id in removals {
        check()?;
        let _removed = client.delete_json(&format!("{membership}/{}", encode(&id)), b"");
        current.remove(&id);
        if list(client, &membership, false, &mut check)? != current {
            return Err(Error::Conflict);
        }
    }
    for (id, path) in &desired {
        if current.get(id) == Some(path) {
            continue;
        }
        check()?;
        let _added = client.put_json(&format!("{membership}/{}", encode(id)), b"");
        current.insert(id.clone(), path.clone());
        if list(client, &membership, false, &mut check)? != current {
            return Err(Error::Conflict);
        }
    }
    if current != desired {
        return Err(Error::Conflict);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufReader, net::TcpListener};
    const GROUP: &str = r#"[{"id":"engineering-id","name":"engineering","path":"/engineering"}]"#;
    const OLD: &str = r#"[{"id":"nested-id","name":"engineering","path":"/division/engineering"}]"#;
    #[test]
    fn exact_membership_converges_and_verifies_each_write() {
        for mode in [
            "update",
            "create",
            "noop",
            "uncertain",
            "drift",
            "remove_failed",
            "add_failed",
            "revoked",
        ] {
            let base = "/admin/realms/realm/groups";
            let membership = "/admin/realms/realm/users/subject/groups";
            let catalog = format!("{base}?first=0&max=200&briefRepresentation=false");
            let listed = format!("{membership}?first=0&max=200&briefRepresentation=false");
            let mut steps = vec![(
                "GET",
                catalog.clone(),
                200,
                if mode == "create" { "[]" } else { GROUP },
            )];
            if mode == "create" {
                steps.push(("POST", base.into(), 409, "{}"));
                steps.push(("GET", catalog, 200, GROUP));
            }
            steps.push((
                "GET",
                listed.clone(),
                200,
                if mode == "noop" { GROUP } else { OLD },
            ));
            if mode != "noop" {
                steps.push((
                    "GET",
                    listed.clone(),
                    200,
                    if mode == "drift" { "[]" } else { OLD },
                ));
                if !matches!(mode, "drift" | "revoked") {
                    steps.push((
                        "DELETE",
                        format!("{membership}/nested-id"),
                        if mode == "uncertain" { 500 } else { 204 },
                        "null",
                    ));
                    steps.push((
                        "GET",
                        listed.clone(),
                        200,
                        if mode == "remove_failed" { OLD } else { "[]" },
                    ));
                    if mode != "remove_failed" {
                        steps.push((
                            "PUT",
                            format!("{membership}/engineering-id"),
                            if mode == "uncertain" { 500 } else { 204 },
                            "null",
                        ));
                        steps.push((
                            "GET",
                            listed,
                            200,
                            if mode == "add_failed" { "[]" } else { GROUP },
                        ));
                    }
                }
            }
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
            let worker = std::thread::spawn(move || {
                for (method, path, status, body) in steps {
                    let end = Instant::now() + Duration::from_secs(5);
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((s, _)) => break s,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(Instant::now() < end, "{mode}: missing {method} {path}");
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(e) => panic!("{e}"),
                        }
                    };
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let request = crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                    assert_eq!(request.method, method);
                    assert_eq!(request.target, path);
                    if method == "POST" {
                        assert_eq!(
                            json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap(),
                            json::parse(r#"{"name":"engineering"}"#).unwrap()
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
            let result = ensure(&client, "realm", "subject", &["engineering".into()], || {
                checks += 1;
                if mode == "revoked" && checks == 4 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            });
            if matches!(mode, "update" | "create" | "noop" | "uncertain") {
                assert_eq!(result, Ok(()), "{mode}");
            } else {
                assert!(result.is_err(), "{mode}");
            }
            worker.join().unwrap();
        }
    }
    #[test]
    fn pagination_rejects_duplicate_ids() {
        for duplicate in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
            let worker = std::thread::spawn(move || {
                for first in [0, 200] {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let request = crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                    assert!(request.target.contains(&format!("first={first}")));
                    let start = if duplicate { 0 } else { first };
                    let count = if first == 0 { 200 } else { 1 };
                    let rows = (start..start + count)
                        .map(|i| {
                            Value::Object(Object::from([
                                ("id".into(), Value::String(format!("id-{i}"))),
                                ("name".into(), Value::String(format!("g-{i}"))),
                                ("path".into(), Value::String(format!("/g-{i}"))),
                            ]))
                        })
                        .collect();
                    crate::http::write_response(
                        &mut socket,
                        &crate::http::Response::json(200, &Value::Array(rows)),
                        false,
                    )
                    .unwrap();
                }
            });
            let result = list(&client, "/groups", true, &mut || Ok(()));
            if duplicate {
                assert_eq!(result, Err(Error::Conflict));
            } else {
                assert_eq!(result.unwrap().len(), 201);
            }
            worker.join().unwrap();
        }
    }
}
