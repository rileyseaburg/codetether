//! Owned Keycloak confidential-client creation with exact post-write verification.
use super::Workload;
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    keycloak_admin::valid_realm,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Unavailable,
}
pub(super) fn encode(s: &str) -> String {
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
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control) =>
        {
            Ok(s)
        }
        _ => Err(Error::Conflict),
    }
}
fn inspect(value: Value, w: &Workload) -> Result<String, Error> {
    let Value::Object(o) = value else {
        return Err(Error::Conflict);
    };
    if text(&o, "clientId")? != w.client_id || text(&o, "protocol")? != "openid-connect" {
        return Err(Error::Conflict);
    }
    for (key, expected) in [
        ("enabled", true),
        ("publicClient", false),
        ("standardFlowEnabled", false),
        ("implicitFlowEnabled", false),
        ("directAccessGrantsEnabled", false),
        ("serviceAccountsEnabled", true),
    ] {
        if o.get(key) != Some(&Value::Bool(expected)) {
            return Err(Error::Conflict);
        }
    }
    let Some(Value::Object(attributes)) = o.get("attributes") else {
        return Err(Error::Conflict);
    };
    if text(attributes, "codetether.spiffe_id")? != w.spiffe_id {
        return Err(Error::Conflict);
    }
    let id = text(&o, "id")?;
    if id.len() > 256 || matches!(id, "." | "..") {
        return Err(Error::Conflict);
    }
    Ok(id.into())
}
pub(super) fn lookup(client: &LocalClient, path: &str, w: &Workload) -> Result<Option<String>, Error> {
    let response = client.get_json(path).map_err(|_| Error::Unavailable)?;
    if response.status != 200 || response.body.len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    let Value::Array(mut rows) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    match rows.len() {
        0 => Ok(None),
        1 => inspect(rows.remove(0), w).map(Some),
        _ => Err(Error::Conflict),
    }
}
/// The caller supplies an explicitly configured managed realm and a dedicated
/// provisioner gateway. No human password or general admin credential fallback.
pub fn ensure(
    client: &LocalClient,
    realm: &str,
    managed_realm: &str,
    w: &Workload,
    display_name: &str,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<String, Error> {
    if !valid_realm(realm)
        || realm != managed_realm
        || w.client_id.is_empty()
        || w.client_id.len() > 256
        || w.client_id.chars().any(char::is_control)
        || display_name.is_empty()
        || display_name.chars().count() > 100
        || display_name.chars().any(char::is_control)
        || w.spiffe_id.is_empty()
    {
        return Err(Error::Invalid);
    }
    let path = format!("/admin/realms/{realm}/clients");
    // Asking for two catches ambiguous matches instead of silently choosing one.
    let query = format!("{path}?clientId={}&first=0&max=2", encode(&w.client_id));
    check()?;
    if let Some(id) = lookup(client, &query, w)? {
        return Ok(id);
    }
    let mut body = Object::from([
        ("clientId".into(), Value::String(w.client_id.clone())),
        ("name".into(), Value::String(display_name.into())),
        ("protocol".into(), Value::String("openid-connect".into())),
        (
            "attributes".into(),
            Value::Object(Object::from([(
                "codetether.spiffe_id".into(),
                Value::String(w.spiffe_id.clone()),
            )])),
        ),
    ]);
    for (key, enabled) in [
        ("enabled", true),
        ("publicClient", false),
        ("standardFlowEnabled", false),
        ("implicitFlowEnabled", false),
        ("directAccessGrantsEnabled", false),
        ("serviceAccountsEnabled", true),
    ] {
        body.insert(key.into(), Value::Bool(enabled));
    }
    check()?;
    let _created = client.post_json(&path, json::encode(&Value::Object(body)).as_bytes());
    check()?;
    lookup(client, &query, w)?.ok_or(Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::BufReader,
        net::TcpListener,
        time::{Duration, Instant},
    };
    fn workload() -> Workload {
        Workload {
            namespace: "ns".into(),
            service_account: "sa".into(),
            client_id: "client".into(),
            username: "user".into(),
            email: "user@agents.invalid".into(),
            spiffe_id: "spiffe://example/ns/ns/sa/sa".into(),
        }
    }
    fn representation() -> Value {
        json::parse(r#"{"id":"client-uuid","clientId":"client","protocol":"openid-connect","enabled":true,"publicClient":false,"standardFlowEnabled":false,"implicitFlowEnabled":false,"directAccessGrantsEnabled":false,"serviceAccountsEnabled":true,"attributes":{"codetether.spiffe_id":"spiffe://example/ns/ns/sa/sa"}}"#).unwrap()
    }
    #[test]
    fn rejects_incompatible_clients() {
        let w = workload();
        for key in [
            "enabled",
            "publicClient",
            "standardFlowEnabled",
            "implicitFlowEnabled",
            "directAccessGrantsEnabled",
            "serviceAccountsEnabled",
        ] {
            let Value::Object(mut o) = representation() else {
                panic!()
            };
            let Some(Value::Bool(b)) = o.get(key) else {
                panic!()
            };
            o.insert(key.into(), Value::Bool(!b));
            assert_eq!(inspect(Value::Object(o), &w), Err(Error::Conflict));
        }
        for (key, value) in [
            ("attributes", Value::Object(Object::new())),
            ("id", Value::String(String::new())),
            ("clientId", Value::String("foreign".into())),
        ] {
            let Value::Object(mut o) = representation() else {
                panic!()
            };
            o.insert(key.into(), value);
            assert_eq!(inspect(Value::Object(o), &w), Err(Error::Conflict));
        }
    }
    #[test]
    fn creates_and_reconciles_without_duplicate_writes() {
        for mode in [
            "create",
            "conflict",
            "uncertain",
            "existing",
            "ambiguous",
            "missing",
            "revoked",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
            let server = std::thread::spawn(move || {
                let count = if matches!(mode, "existing" | "ambiguous" | "revoked") {
                    1
                } else {
                    3
                };
                for step in 0..count {
                    let end = Instant::now() + Duration::from_secs(5);
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((s, _)) => break s,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(Instant::now() < end);
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(e) => panic!("{e}"),
                        }
                    };
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let request = crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                    let (status, body) = if step == 1 {
                        assert_eq!(request.method, "POST");
                        assert_eq!(request.target, "/admin/realms/realm/clients");
                        let Value::Object(mut created) =
                            json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap()
                        else {
                            panic!()
                        };
                        assert!(!created.contains_key("secret"));
                        created.insert("id".into(), Value::String("client-uuid".into()));
                        assert_eq!(
                            inspect(Value::Object(created), &workload()),
                            Ok("client-uuid".into())
                        );
                        (
                            match mode {
                                "conflict" => 409,
                                "uncertain" => 500,
                                _ => 201,
                            },
                            Value::Object(Object::new()),
                        )
                    } else {
                        assert_eq!(request.method, "GET");
                        assert_eq!(
                            request.target,
                            "/admin/realms/realm/clients?clientId=client&first=0&max=2"
                        );
                        (
                            200,
                            Value::Array(if mode == "ambiguous" {
                                vec![representation(), representation()]
                            } else if mode == "existing" || (step == 2 && mode != "missing") {
                                vec![representation()]
                            } else {
                                vec![]
                            }),
                        )
                    };
                    crate::http::write_response(
                        &mut socket,
                        &crate::http::Response::json(status, &body),
                        false,
                    )
                    .unwrap();
                }
            });
            let mut checks = 0;
            let result = ensure(&client, "realm", "realm", &workload(), "Manager", || {
                checks += 1;
                if mode == "revoked" && checks == 2 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            });
            if matches!(mode, "ambiguous" | "missing" | "revoked") {
                assert!(result.is_err(), "{mode}");
            } else {
                assert_eq!(result, Ok("client-uuid".into()), "{mode}");
            }
            server.join().unwrap();
        }
    }
    #[test]
    fn refuses_unmanaged_realms_before_io() {
        let client =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(1)).unwrap();
        assert_eq!(
            ensure(
                &client,
                "other",
                "realm",
                &workload(),
                "Manager",
                || panic!()
            ),
            Err(Error::Invalid)
        );
    }
}
