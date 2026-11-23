//! Verified profile updates for a workload's owned Keycloak service account.
use super::{
    Workload,
    keycloak_client::{self, Error, encode},
};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
fn read(client: &LocalClient, path: &str, w: &Workload) -> Result<(String, Object), Error> {
    let r = client.get_json(path).map_err(|_| Error::Unavailable)?;
    if r.status != 200 || r.body.len() > 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    let Value::Object(user) =
        json::parse(std::str::from_utf8(&r.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    let Some(Value::String(id)) = user.get("id") else {
        return Err(Error::Conflict);
    };
    if id.is_empty()
        || id.len() > 256
        || matches!(id.as_str(), "." | "..")
        || id.chars().any(char::is_control)
    {
        return Err(Error::Conflict);
    }
    // This optional field names the clientId, not its internal UUID. The dedicated
    // service-account endpoint remains the binding when older servers omit it.
    if let Some(link) = user.get("serviceAccountClientId")
        && link != &Value::String(w.client_id.clone())
    {
        return Err(Error::Conflict);
    }
    Ok((id.clone(), user))
}
fn desired(w: &Workload, name: &str) -> Object {
    Object::from([
        ("email".into(), Value::String(w.email.clone())),
        ("emailVerified".into(), Value::Bool(true)),
        ("firstName".into(), Value::String(name.into())),
        ("enabled".into(), Value::Bool(true)),
    ])
}
fn conforms(user: &Object, desired: &Object) -> bool {
    desired.iter().all(|(k, v)| user.get(k) == Some(v))
}
/// Ensure client ownership, update only the profile fields, and return the
/// verified subject. Callers must record attempts durably before calling.
pub fn ensure(
    client: &LocalClient,
    realm: &str,
    managed_realm: &str,
    w: &Workload,
    name: &str,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<String, Error> {
    if w.email.is_empty() || w.email.len() > 320 || w.email.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let uuid = keycloak_client::ensure(client, realm, managed_realm, w, name, &mut check)?;
    let endpoint = format!(
        "/admin/realms/{realm}/clients/{}/service-account-user",
        encode(&uuid)
    );
    check()?;
    let (subject, user) = read(client, &endpoint, w)?;
    let profile = desired(w, name);
    if !conforms(&user, &profile) {
        check()?;
        let _written = client.put_json(
            &format!("/admin/realms/{realm}/users/{}", encode(&subject)),
            json::encode(&Value::Object(profile.clone())).as_bytes(),
        );
        check()?;
        let (after, user) = read(client, &endpoint, w)?;
        if after != subject || !conforms(&user, &profile) {
            return Err(Error::Conflict);
        }
    }
    // Recheck the client UUID and SPIFFE ownership after profile convergence.
    check()?;
    let query = format!(
        "/admin/realms/{realm}/clients?clientId={}&first=0&max=2",
        encode(&w.client_id)
    );
    if keycloak_client::lookup(client, &query, w)? != Some(uuid) {
        return Err(Error::Conflict);
    }
    Ok(subject)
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
    fn client_value(id: &str) -> Value {
        let Value::Object(mut o)=json::parse(r#"{"clientId":"client","protocol":"openid-connect","enabled":true,"publicClient":false,"standardFlowEnabled":false,"implicitFlowEnabled":false,"directAccessGrantsEnabled":false,"serviceAccountsEnabled":true,"attributes":{"codetether.spiffe_id":"spiffe://example/ns/ns/sa/sa"}}"#).unwrap()else{panic!()};
        o.insert("id".into(), Value::String(id.into()));
        Value::Array(vec![Value::Object(o)])
    }
    fn user(id: &str, ready: bool) -> Value {
        let mut o = if ready {
            desired(&workload(), "Manager")
        } else {
            Object::new()
        };
        o.insert("id".into(), Value::String(id.into()));
        o.insert(
            "serviceAccountClientId".into(),
            Value::String("client".into()),
        );
        o.insert(
            "credentials".into(),
            json::parse(r#"[{"secretData":"do-not-copy"}]"#).unwrap(),
        );
        Value::Object(o)
    }
    #[test]
    fn profiles_are_verified_without_copying_credentials() {
        for mode in [
            "update",
            "noop",
            "uncertain",
            "wrong_subject",
            "wrong_client",
            "wrong_link",
            "unconfirmed",
            "revoked",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
            let worker = std::thread::spawn(move || {
                let steps = match mode {
                    "noop" => 3,
                    "wrong_link" | "revoked" => 2,
                    "wrong_subject" | "unconfirmed" => 4,
                    _ => 5,
                };
                for step in 0..steps {
                    let end = Instant::now() + Duration::from_secs(5);
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((s, _)) => break s,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(Instant::now() < end, "missing request {step} in {mode}");
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(e) => panic!("{e}"),
                        }
                    };
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let request = crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                    let (code, body) = if step == 0 || step == 4 || (mode == "noop" && step == 2) {
                        assert_eq!(request.method, "GET");
                        assert_eq!(
                            request.target,
                            "/admin/realms/realm/clients?clientId=client&first=0&max=2"
                        );
                        (
                            200,
                            client_value(if mode == "wrong_client" && step == 4 {
                                "new-client"
                            } else {
                                "uuid"
                            }),
                        )
                    } else if step == 2 {
                        assert_eq!(request.method, "PUT");
                        assert_eq!(request.target, "/admin/realms/realm/users/subject");
                        assert_eq!(
                            json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap(),
                            Value::Object(desired(&workload(), "Manager"))
                        );
                        (if mode == "uncertain" { 500 } else { 204 }, Value::Null)
                    } else {
                        assert_eq!(request.method, "GET");
                        assert_eq!(
                            request.target,
                            "/admin/realms/realm/clients/uuid/service-account-user"
                        );
                        let mut body = user(
                            if mode == "wrong_subject" && step == 3 {
                                "other-subject"
                            } else {
                                "subject"
                            },
                            mode == "noop" || (step == 3 && mode != "unconfirmed"),
                        );
                        if mode == "wrong_link" {
                            let Value::Object(ref mut o) = body else {
                                panic!()
                            };
                            o.insert(
                                "serviceAccountClientId".into(),
                                Value::String("foreign-client".into()),
                            );
                        }
                        (200, body)
                    };
                    crate::http::write_response(
                        &mut socket,
                        &crate::http::Response::json(code, &body),
                        false,
                    )
                    .unwrap();
                }
            });
            let mut checks = 0;
            let result = ensure(&client, "realm", "realm", &workload(), "Manager", || {
                checks += 1;
                if mode == "revoked" && checks == 3 {
                    Err(Error::Forbidden)
                } else {
                    Ok(())
                }
            });
            if matches!(mode, "update" | "noop" | "uncertain") {
                assert_eq!(result, Ok("subject".into()), "{mode}");
            } else {
                assert!(result.is_err(), "{mode}");
            }
            worker.join().unwrap();
        }
    }
}
