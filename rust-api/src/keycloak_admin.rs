//! Bounded native Keycloak Admin REST reads through an authenticated local gateway.
use crate::{
    http::client::LocalClient,
    json::{self, Value},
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
#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufReader, net::TcpListener};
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
