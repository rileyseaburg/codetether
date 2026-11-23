//! Read-only observation of a previously admitted realm import. This does not
//! prove the user's password value or provide a transactional remote snapshot.
use super::tenant_realm::{Error, Import};
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub realm: String,
    pub admin_id: String,
    /// Keycloak exposes credential presence, not the original password value.
    pub password_present: bool,
}
fn object(value: &Value) -> Result<&Object, Error> {
    match value {
        Value::Object(o) => Ok(o),
        _ => Err(Error::Unknown),
    }
}
fn string<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unknown),
    }
}
fn array(value: &Value) -> Result<&[Value], Error> {
    match value {
        Value::Array(a) => Ok(a),
        _ => Err(Error::Unknown),
    }
}
fn component(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn subset(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Object(a), Value::Object(b)) => a
            .iter()
            .all(|(k, v)| b.get(k).is_some_and(|x| subset(v, x))),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|v| b.iter().filter(|x| subset(v, x)).count() == 1)
        }
        _ => expected == actual,
    }
}
fn get(
    client: &LocalClient,
    path: &str,
    authorize: &mut impl FnMut() -> bool,
) -> Result<Option<Value>, Error> {
    if !authorize() {
        return Err(Error::Forbidden);
    }
    let response = client.get_json(path).map_err(|_| Error::Unknown)?;
    if !authorize() {
        return Err(Error::Forbidden);
    }
    if response.status == 404 {
        return Ok(None);
    }
    if response.status != 200 {
        return Err(match response.status {
            401 | 403 => Error::Rejected(response.status),
            _ => Error::Unknown,
        });
    }
    json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unknown)?)
        .map(Some)
        .map_err(|_| Error::Unknown)
}
fn required(
    client: &LocalClient,
    path: &str,
    authorize: &mut impl FnMut() -> bool,
) -> Result<Value, Error> {
    get(client, path, authorize)?.ok_or(Error::Conflict)
}
impl Import {
    /// None means absent at observation time, never permission to retry a write.
    /// The caller must retain its original durable admission and secret refs.
    pub fn inspect(
        &self,
        client: &LocalClient,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Option<Observation>, Error> {
        let expected = json::parse(&self.body).map_err(|_| Error::Invalid)?;
        let expected = object(&expected)?;
        let root = format!("/admin/realms/{}", component(&self.realm));
        let Some(actual) = get(client, &root, &mut authorize)? else {
            return Ok(None);
        };
        let mut realm = expected.clone();
        for key in ["clients", "users", "roles"] {
            realm.remove(key);
        }
        if !subset(&Value::Object(realm.clone()), &actual) {
            return Err(Error::Conflict);
        }
        for expected_client in array(expected.get("clients").ok_or(Error::Invalid)?)? {
            let wanted = object(expected_client)?;
            let client_id = string(wanted, "clientId")?;
            let clients = required(
                client,
                &format!(
                    "{root}/clients?clientId={}&search=false",
                    component(client_id)
                ),
                &mut authorize,
            )?;
            let clients = array(&clients)?;
            if clients.len() != 1 {
                return Err(Error::Conflict);
            }
            let actual = object(&clients[0])?;
            if string(actual, "clientId")? != client_id {
                return Err(Error::Conflict);
            }
            let id = component(string(actual, "id")?);
            let mut wanted = wanted.clone();
            let secret = wanted.remove("secret");
            let mappers = wanted.remove("protocolMappers").ok_or(Error::Invalid)?;
            // Keycloak omits this false flag for clients without authorization.
            if wanted.get("authorizationServicesEnabled") == Some(&Value::Bool(false))
                && !actual.contains_key("authorizationServicesEnabled")
            {
                wanted.remove("authorizationServicesEnabled");
            }
            if !subset(&Value::Object(wanted), &clients[0]) {
                return Err(Error::Conflict);
            }
            let found = required(
                client,
                &format!("{root}/clients/{id}/protocol-mappers/models"),
                &mut authorize,
            )?;
            for mapper in array(&mappers)? {
                let name = string(object(mapper)?, "name")?;
                let matching: Vec<_> = array(&found)?
                    .iter()
                    .filter(|v| object(v).ok().and_then(|o| string(o, "name").ok()) == Some(name))
                    .collect();
                if matching.len() != 1 || !subset(mapper, matching[0]) {
                    return Err(Error::Conflict);
                }
            }
            if let Some(secret) = secret {
                let actual = required(
                    client,
                    &format!("{root}/clients/{id}/client-secret"),
                    &mut authorize,
                )?;
                if object(&actual)?.get("value") != Some(&secret) {
                    return Err(Error::Conflict);
                }
            }
        }
        let users = array(expected.get("users").ok_or(Error::Invalid)?)?;
        let mut user = object(users.first().ok_or(Error::Invalid)?)?.clone();
        user.remove("credentials");
        user.remove("realmRoles");
        let user_path = format!("{root}/users/{}", component(&self.admin_id));
        let actual = required(client, &user_path, &mut authorize)?;
        for key in ["firstName", "lastName"] {
            if user.get(key) == Some(&Value::String(String::new()))
                && !object(&actual)?.contains_key(key)
            {
                user.remove(key);
            }
        }
        if !subset(&Value::Object(user), &actual) {
            return Err(Error::Conflict);
        }
        let role = required(client, &format!("{root}/roles/admin"), &mut authorize)?;
        let roles = object(expected.get("roles").ok_or(Error::Invalid)?)?;
        let expected_role = array(roles.get("realm").ok_or(Error::Invalid)?)?
            .first()
            .ok_or(Error::Invalid)?;
        if !subset(expected_role, &role) {
            return Err(Error::Conflict);
        }
        let role_id = string(object(&role)?, "id")?;
        let mappings = required(
            client,
            &format!("{user_path}/role-mappings/realm"),
            &mut authorize,
        )?;
        if array(&mappings)?
            .iter()
            .filter(|v| {
                object(v).ok().is_some_and(|o| {
                    string(o, "id").ok() == Some(role_id) && string(o, "name").ok() == Some("admin")
                })
            })
            .count()
            != 1
        {
            return Err(Error::Conflict);
        }
        let credentials = required(client, &format!("{user_path}/credentials"), &mut authorize)?;
        let password_present = array(&credentials)?
            .iter()
            .any(|v| object(v).ok().and_then(|o| string(o, "type").ok()) == Some("password"));
        if !password_present {
            return Err(Error::Conflict);
        }
        // Detect a realm replacement during the sequence, without claiming a
        // transaction across the independent Keycloak reads.
        let again = required(client, &root, &mut authorize)?;
        if !subset(&Value::Object(realm), &again) {
            return Err(Error::Conflict);
        }
        Ok(Some(Observation {
            realm: self.realm.clone(),
            admin_id: self.admin_id.clone(),
            password_present,
        }))
    }
}
