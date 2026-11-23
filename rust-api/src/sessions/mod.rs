//! Durable Keycloak session records; this module does not verify OAuth tokens.
mod store;
use crate::{
    json::{Object, Value},
    timestamp::Timestamp,
};
pub use store::{RefreshTicket, RevocationTicket, SessionStore};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRecord,
    Conflict,
    Redis(crate::redis::Error),
}
impl From<crate::redis::Error> for Error {
    fn from(value: crate::redis::Error) -> Self {
        Self::Redis(value)
    }
}
/// No Debug implementation: session records contain access and refresh tokens.
pub struct Session {
    fields: Object,
    expires: Timestamp,
}
impl Session {
    /// Decode the legacy stored shape. This is not evidence of authentication.
    pub fn from_stored(value: Value, now: &Timestamp) -> Result<Self, Error> {
        let Value::Object(mut fields) = value else {
            return Err(Error::InvalidRecord);
        };
        for key in ["user_id", "email", "username", "name", "session_id"] {
            if !matches!(fields.get(key), Some(Value::String(_))) {
                return Err(Error::InvalidRecord);
            }
        }
        default(&mut fields, "access_token", Value::String(String::new()));
        for key in ["refresh_token", "tenant_id", "realm_name"] {
            default(&mut fields, key, Value::Null);
            if !matches!(fields.get(key), Some(Value::String(_) | Value::Null)) {
                return Err(Error::InvalidRecord);
            }
        }
        if !matches!(fields.get("access_token"), Some(Value::String(_))) {
            return Err(Error::InvalidRecord);
        }
        default(&mut fields, "device_info", Value::Object(Object::new()));
        default(&mut fields, "roles", Value::Array(Vec::new()));
        if !matches!(fields.get("device_info"), Some(Value::Object(_))) {
            return Err(Error::InvalidRecord);
        }
        if !matches!(fields.get("roles"), Some(Value::Array(roles)) if roles.iter().all(|r| matches!(r, Value::String(_))))
        {
            return Err(Error::InvalidRecord);
        }
        for key in ["created_at", "last_activity"] {
            default(&mut fields, key, Value::String(now.isoformat()));
        }
        for key in ["expires_at", "created_at", "last_activity"] {
            let value = fields.get(key).ok_or(Error::InvalidRecord)?;
            if !matches!(value, Value::String(_)) {
                return Err(Error::InvalidRecord);
            }
            let time = Timestamp::from_value(value).map_err(|_| Error::InvalidRecord)?;
            fields.insert(key.into(), Value::String(time.isoformat()));
        }
        let expires =
            Timestamp::from_value(&fields["expires_at"]).map_err(|_| Error::InvalidRecord)?;
        let session = Self { fields, expires };
        if session.id().is_empty() || session.id().starts_with("token:") {
            return Err(Error::InvalidRecord);
        }
        Ok(session)
    }
    pub fn id(&self) -> &str {
        let Value::String(id) = &self.fields["session_id"] else {
            unreachable!()
        };
        id
    }
    pub fn access_token(&self) -> &str {
        let Value::String(token) = &self.fields["access_token"] else {
            unreachable!()
        };
        token
    }
    pub fn refresh_token(&self) -> Option<&str> {
        if let Value::String(token) = &self.fields["refresh_token"] {
            Some(token)
        } else {
            None
        }
    }
    /// Public session metadata must never include tokens or unknown input fields.
    pub fn public_value(&self) -> Value {
        let names = [
            "user_id",
            "email",
            "username",
            "name",
            "session_id",
            "expires_at",
            "created_at",
            "last_activity",
            "device_info",
            "roles",
            "tenant_id",
            "realm_name",
        ];
        Value::Object(
            names
                .into_iter()
                .map(|key| (key.into(), self.fields[key].clone()))
                .collect(),
        )
    }
    fn stored_value(&self) -> Value {
        let Value::Object(mut value) = self.public_value() else {
            unreachable!()
        };
        value.insert(
            "access_token".into(),
            Value::String(self.access_token().into()),
        );
        value.insert(
            "refresh_token".into(),
            self.refresh_token()
                .map(|s| Value::String(s.into()))
                .unwrap_or(Value::Null),
        );
        Value::Object(value)
    }
    pub fn valid_at(&self, now: &Timestamp) -> Result<bool, Error> {
        Ok(now
            .compare_naive(&self.expires)
            .map_err(|_| Error::InvalidRecord)?
            .is_lt())
    }
    fn touch(&mut self, now: &Timestamp) {
        self.fields
            .insert("last_activity".into(), Value::String(now.isoformat()));
    }
}
fn default(fields: &mut Object, key: &str, value: Value) {
    if !fields.contains_key(key) {
        fields.insert(key.into(), value);
    }
}

pub mod authorization;
pub mod authorization_browser;
