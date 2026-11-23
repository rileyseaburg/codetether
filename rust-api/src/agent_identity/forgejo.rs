//! Forgejo's existing SPIFFE bridge receipt projection over a local TLS gateway.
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
const STRINGS: &[&str] = &[
    "provisioning_id",
    "persona_id",
    "spiffe_id",
    "keycloak_subject",
    "username",
    "display_name",
    "email",
    "keycloak_realm",
    "opa_policy_binding_id",
    "opa_policy_revision",
    "provenance_id",
];
fn payload(receipt: &Value) -> Result<Value, Error> {
    let Value::Object(receipt) = receipt else {
        return Err(Error::Invalid);
    };
    let mut body = Object::new();
    for key in STRINGS {
        let Some(Value::String(s)) = receipt.get(*key) else {
            return Err(Error::Invalid);
        };
        if s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        body.insert((*key).into(), Value::String(s.clone()));
    }
    for key in ["realm_roles", "groups"] {
        let Some(Value::Array(a)) = receipt.get(key) else {
            return Err(Error::Invalid);
        };
        if a.is_empty()||a.len()>1024||a.iter().any(|v|!matches!(v,Value::String(s) if !s.is_empty()&&s.len()<=63&&!s.chars().any(char::is_control))){return Err(Error::Invalid)}
        body.insert(key.into(), Value::Array(a.clone()));
    }
    Ok(Value::Object(body))
}
/// Publish the exact verified receipt after committing its identity binding.
/// The client must use the dedicated Forgejo bridge token via `with_token`.
/// The caller persists the attempt and returned ID; this call never retries.
pub fn publish(
    client: &LocalClient,
    receipt: &Value,
    mut authorize: impl FnMut() -> Result<(), Error>,
) -> Result<u64, Error> {
    let body = payload(receipt)?;
    let body = json::encode(&body);
    if body.len() > 65536 {
        return Err(Error::Invalid);
    }
    authorize()?;
    let response = client
        .post_json("/api/v1/spiffe/identities", body.as_bytes())
        .map_err(|_| Error::Unavailable)?;
    if response.status == 409 {
        return Err(Error::Conflict);
    }
    if !matches!(response.status, 200 | 201) || response.body.len() > 65536 {
        return Err(Error::Unavailable);
    }
    let Value::Object(o) =
        json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?
    else {
        return Err(Error::Invalid);
    };
    let Some(Value::Number(n)) = o.get("id") else {
        return Err(Error::Invalid);
    };
    let id = n.as_str().parse::<u64>().map_err(|_| Error::Invalid)?;
    if id == 0 || id > i64::MAX as u64 {
        return Err(Error::Invalid);
    }
    Ok(id)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufReader, net::TcpListener, time::Duration};
    fn receipt() -> Value {
        let Value::Object(f) = json::parse(include_str!(
            "../../tests/fixtures/agent_identity_contract.json"
        ))
        .unwrap() else {
            panic!()
        };
        f.get("receipt").unwrap().clone()
    }
    #[test]
    fn publishes_exact_fields_and_validates_acknowledgments() {
        for (status, body, expected) in [
            (201, r#"{"id":7}"#, Ok(7)),
            (200, r#"{"id":7}"#, Ok(7)),
            (409, "{}", Err(Error::Conflict)),
            (503, "{}", Err(Error::Unavailable)),
            (200, r#"{"id":true}"#, Err(Error::Invalid)),
            (200, r#"{"id":0}"#, Err(Error::Invalid)),
            (200, r#"{"id":-1}"#, Err(Error::Invalid)),
            (200, r#"{"id":7.0}"#, Err(Error::Invalid)),
            (200, r#"{"id":9223372036854775808}"#, Err(Error::Invalid)),
            (200, r#"{"id":"7"}"#, Err(Error::Invalid)),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(2))
                .unwrap()
                .with_token("bridge-token")
                .unwrap();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let request = crate::http::read_request(&mut BufReader::new(&socket)).unwrap();
                assert_eq!(request.method, "POST");
                assert_eq!(request.target, "/api/v1/spiffe/identities");
                assert_eq!(
                    request.header_values("authorization").next(),
                    Some(b"token bridge-token".as_slice())
                );
                assert_eq!(
                    json::parse(std::str::from_utf8(&request.body).unwrap()).unwrap(),
                    receipt()
                );
                crate::http::write_response(
                    &mut socket,
                    &crate::http::Response::json(status, &json::parse(body).unwrap()),
                    false,
                )
                .unwrap();
            });
            let Value::Object(mut input) = receipt() else {
                panic!()
            };
            input.insert("secret".into(), Value::String("must-not-leave".into()));
            let mut checks = 0;
            assert_eq!(
                publish(&client, &Value::Object(input), || {
                    checks += 1;
                    Ok(())
                }),
                expected
            );
            assert_eq!(checks, 1);
            server.join().unwrap();
        }
    }
    #[test]
    fn denied_or_incomplete_receipts_never_reach_network() {
        let client =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(1)).unwrap();
        assert_eq!(
            publish(&client, &receipt(), || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        assert_eq!(
            publish(&client, &Value::Object(Object::new()), || panic!(
                "invalid input passed"
            )),
            Err(Error::Invalid)
        );
    }
}
