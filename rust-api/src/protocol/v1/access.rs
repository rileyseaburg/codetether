//! Bind one verified identity to method/tenant and resource policy decisions.
//! Construct per HTTP request with that request's credential verifier.
use super::dispatch::Error;
use crate::{
    json::{Object, Value},
    policy::{
        Opa, Rule,
        access::{IdentityVerifier, PolicyAccess, ResourceResolver},
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::{AccessError, TaskAccess},
};
use std::cell::RefCell;
struct Authorized {
    user: Object,
    permission: &'static str,
}
impl IdentityVerifier for Authorized {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.user.clone())
    }
}
pub struct RequestPolicy<'a, I: IdentityVerifier, R: ResourceResolver> {
    identity: &'a I,
    resources: &'a R,
    opa: &'a Opa,
    roles: &'a RoleConfig,
    authorized: RefCell<Option<Authorized>>,
}
impl<'a, I: IdentityVerifier, R: ResourceResolver> RequestPolicy<'a, I, R> {
    pub fn new(identity: &'a I, resources: &'a R, opa: &'a Opa, roles: &'a RoleConfig) -> Self {
        Self {
            identity,
            resources,
            opa,
            roles,
            authorized: RefCell::new(None),
        }
    }
    pub fn authorize(&self, method: &str, requested_tenant: Option<&str>) -> Result<(), Error> {
        self.authorized.replace(None);
        let permission = match method {
            "SendMessage" | "SendStreamingMessage" => "tasks:execute",
            "GetTask" | "ListTasks" | "SubscribeToTask" => "tasks:read",
            "CancelTask" => "tasks:write",
            _ => return Err(Error::InvalidParams),
        };
        let user = self.identity.verify().map_err(map_error)?;
        let Some(Value::String(tenant)) = user.get("tenant_id") else {
            return Err(Error::Forbidden);
        };
        if tenant.is_empty() || requested_tenant.is_some_and(|requested| requested != tenant) {
            return Err(Error::Forbidden);
        }
        let resource = Object::from([("tenant_id".into(), Value::String(tenant.clone()))]);
        let input = build_input(&user, permission, &resource, self.roles)
            .map_err(|_| Error::Unauthorized)?;
        match self.opa.evaluate(Rule::Access, &input) {
            Ok(true) => {
                self.authorized
                    .replace(Some(Authorized { user, permission }));
                Ok(())
            }
            Ok(false) => Err(Error::Forbidden),
            Err(_) => Err(Error::Unavailable),
        }
    }
}
impl<I: IdentityVerifier, R: ResourceResolver> TaskAccess for RequestPolicy<'_, I, R> {
    fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
        let authorized = self.authorized.borrow();
        let user = authorized.as_ref().ok_or(AccessError::Unauthenticated)?;
        if user.permission != permission {
            return Err(AccessError::Forbidden);
        }
        PolicyAccess {
            opa: self.opa,
            identity: user,
            resources: self.resources,
            roles: self.roles,
        }
        .check(permission, id)
    }
}
fn map_error(error: AccessError) -> Error {
    match error {
        AccessError::Unauthenticated => Error::Unauthorized,
        AccessError::Forbidden => Error::Forbidden,
        AccessError::Unavailable => Error::Unavailable,
    }
}
