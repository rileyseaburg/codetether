//! Bounded user and direct realm-role reads using Keycloak Admin REST.
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
    keycloak_admin::{Error, valid_realm},
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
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
fn array(client: &LocalClient, path: &str) -> Result<Vec<Value>, Error> {
    let r = client.get_json(path).map_err(|_| Error::Unavailable)?;
    if r.status != 200 || r.body.len() > 2 * 1024 * 1024 {
        return Err(Error::Unavailable);
    }
    match json::parse(std::str::from_utf8(&r.body).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?
    {
        Value::Array(a) => Ok(a),
        _ => Err(Error::Invalid),
    }
}
fn text(o: &Object, key: &str, required: bool) -> Result<String, Error> {
    match o.get(key) {
        Some(Value::String(s))
            if s.len() <= 4096
                && !s.chars().any(char::is_control)
                && (!required || !s.is_empty()) =>
        {
            Ok(s.clone())
        }
        None | Some(Value::Null) if !required => Ok(String::new()),
        _ => Err(Error::Invalid),
    }
}
fn boolean(o: &Object, key: &str, default: bool) -> Result<Value, Error> {
    match o.get(key) {
        Some(Value::Bool(b)) => Ok(Value::Bool(*b)),
        None => Ok(Value::Bool(default)),
        _ => Err(Error::Invalid),
    }
}
pub fn list(
    client: &LocalClient,
    realm: &str,
    search: &str,
    limit: usize,
    offset: usize,
    mut check: impl FnMut() -> Result<(), Error>,
) -> Result<Vec<Object>, Error> {
    if !valid_realm(realm)
        || !(1..=200).contains(&limit)
        || offset > 1_000_000
        || search.len() > 512
        || search.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    check()?;
    let users = array(
        client,
        &format!(
            "/admin/realms/{realm}/users?first={offset}&max={limit}&search={}",
            encode(search)
        ),
    )?;
    if users.len() > limit {
        return Err(Error::Invalid);
    }
    let mut ids = BTreeSet::new();
    let mut result = Vec::new();
    for user in users {
        let Value::Object(user) = user else {
            return Err(Error::Invalid);
        };
        let id = text(&user, "id", true)?;
        if id.len() > 256 || id == "." || id == ".." || !ids.insert(id.clone()) {
            return Err(Error::Invalid);
        }
        if Instant::now() >= deadline {
            return Err(Error::Unavailable);
        }
        check()?;
        let roles = array(
            client,
            &format!(
                "/admin/realms/{realm}/users/{}/role-mappings/realm",
                encode(&id)
            ),
        )?;
        if roles.len() > 10000 {
            return Err(Error::Invalid);
        }
        let mut names = BTreeSet::new();
        let mut role_ids = BTreeSet::new();
        for role in roles {
            let Value::Object(role) = role else {
                return Err(Error::Invalid);
            };
            let name = text(&role, "name", true)?;
            let role_id = text(&role, "id", true)?;
            if name.len() > 256
                || role_id.len() > 256
                || !names.insert(name)
                || !role_ids.insert(role_id)
                || role.get("clientRole") != Some(&Value::Bool(false))
            {
                return Err(Error::Invalid);
            }
        }
        let first = text(&user, "firstName", false)?;
        let last = text(&user, "lastName", false)?;
        let full = [first.as_str(), last.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let optional = |s: String| {
            if s.is_empty() {
                Value::Null
            } else {
                Value::String(s)
            }
        };
        result.push(Object::from([
            ("id".into(), Value::String(id)),
            ("email".into(), Value::String(text(&user, "email", false)?)),
            (
                "username".into(),
                Value::String(text(&user, "username", false)?),
            ),
            ("first_name".into(), optional(first)),
            ("last_name".into(), optional(last)),
            ("name".into(), optional(full)),
            ("enabled".into(), boolean(&user, "enabled", true)?),
            (
                "email_verified".into(),
                boolean(&user, "emailVerified", false)?,
            ),
            (
                "roles".into(),
                Value::Array(names.into_iter().map(Value::String).collect()),
            ),
        ]));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_untrusted_user_records_before_role_requests() {
        for body in [r#"{}"#, r#"[{"id":".."}]"#, r#"[{"id":false}]"#] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let client =
                LocalClient::new(listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
            let worker = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                crate::http::read_request(&mut std::io::BufReader::new(&socket)).unwrap();
                crate::http::write_response(
                    &mut socket,
                    &crate::http::Response::json(200, &json::parse(body).unwrap()),
                    false,
                )
                .unwrap();
            });
            assert_eq!(
                list(&client, "realm", "", 1, 0, || Ok(())),
                Err(Error::Invalid)
            );
            worker.join().unwrap();
        }
        let client =
            LocalClient::new("127.0.0.1:1".parse().unwrap(), Duration::from_millis(10)).unwrap();
        assert_eq!(
            list(&client, "realm", "", 1, 0, || Err(Error::Forbidden)),
            Err(Error::Forbidden)
        );
        assert_eq!(
            list(&client, "realm", "", 201, 0, || panic!(
                "invalid request reached authorization"
            )),
            Err(Error::Invalid)
        );
    }
}
