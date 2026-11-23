//! OPA sidecar decisions. Identity claims must be verified before reaching here.
pub mod access;
mod config;
pub mod input;
use crate::{
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    InvalidResponse,
}
#[derive(Clone, Copy)]
pub enum Rule {
    Access,
    Authorization,
    Tenant,
    ApiKey,
    OwnedMutation,
}
impl Rule {
    fn path(self) -> &'static str {
        match self {
            Self::Access => "/v1/data/access/allow",
            Self::Authorization => "/v1/data/authz/allow",
            Self::Tenant => "/v1/data/tenants/allow",
            Self::ApiKey => "/v1/data/api_keys/allow",
            Self::OwnedMutation => "/v1/data/tenants/allow_mutation",
        }
    }
}
#[derive(Clone)]
pub struct Opa {
    client: LocalClient,
}
impl Opa {
    pub fn new(address: SocketAddr) -> Result<Self, Error> {
        Ok(Self {
            client: LocalClient::new(address, Duration::from_secs(2))
                .map_err(|_| Error::Unavailable)?,
        })
    }
    /// Input is the policy input object (user, action, resource, provenance).
    /// A missing, null, or nonboolean decision is an error, never permission.
    pub fn evaluate(&self, rule: Rule, input: &Object) -> Result<bool, Error> {
        // Always derive this field locally. Never trust a caller-supplied verdict.
        // OPA combines it with role/scope/tenant rules and retains public routes.
        let mut input = input.clone();
        let allowed = native_provenance_allowed(&input);
        input.insert("native_provenance_allowed".into(), Value::Bool(allowed));
        let body = json::encode(&Value::Object(Object::from([(
            "input".into(),
            Value::Object(input.clone()),
        )])));
        let response = self
            .client
            .post_json(rule.path(), body.as_bytes())
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let value =
            json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::InvalidResponse)?)
                .map_err(|_| Error::InvalidResponse)?;
        let Value::Object(value) = value else {
            return Err(Error::InvalidResponse);
        };
        match value.get("result") {
            Some(Value::Bool(result)) => Ok(*result),
            _ => Err(Error::InvalidResponse),
        }
    }
}

pub mod editor;

fn native_provenance_allowed(input: &Object) -> bool {
    let provenance = match input.get("provenance") {
        None | Some(Value::Null) => return true,
        Some(Value::Object(p)) if p.is_empty() => return true,
        Some(Value::Object(p)) => p,
        _ => return false,
    };
    let Some(Value::String(action)) = input.get("action") else {
        return false;
    };
    let empty = Object::new();
    let resource = match input.get("resource") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(r)) => r,
        _ => return false,
    };
    crate::provenance::verify(
        Some(provenance),
        action,
        resource,
        &crate::provenance::Policy::default(),
    )
    .allowed()
}
