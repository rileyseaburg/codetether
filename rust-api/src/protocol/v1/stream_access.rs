//! Owned authorization for a stream that outlives its initiating HTTP request.
//! Verifiers must retain the request's credentials and revalidate their current
//! validity; decoded claims alone do not implement this contract.
use super::{access::RequestPolicy, dispatch::Error};
use crate::{
    json::{Object, Value},
    policy::{
        Opa,
        access::{IdentityVerifier, PolicyAccess, ResourceResolver},
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::{AccessError, TaskAccess},
};
use std::sync::Arc;

pub struct StreamPolicy<I: IdentityVerifier, R: ResourceResolver> {
    identity: BoundIdentity<I>,
    resources: Arc<R>,
    opa: Arc<Opa>,
    roles: Arc<RoleConfig>,
}
struct BoundIdentity<I> {
    verifier: Arc<I>,
    principal: Object,
    roles: Arc<RoleConfig>,
}
impl<I: IdentityVerifier> IdentityVerifier for BoundIdentity<I> {
    fn verify(&self) -> Result<Object, AccessError> {
        let user = self.verifier.verify()?;
        if principal(&user, &self.roles)? != self.principal {
            return Err(AccessError::Unauthenticated);
        }
        Ok(user)
    }
}
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
impl<I: IdentityVerifier, R: ResourceResolver> StreamPolicy<I, R> {
    /// Authorize before submitting work or opening a subscription. All inputs
    /// are server-owned adapters, never identity fields from the request body.
    pub fn authorize(
        identity: Arc<I>,
        resources: Arc<R>,
        opa: Arc<Opa>,
        roles: Arc<RoleConfig>,
        method: &str,
        tenant: Option<&str>,
    ) -> Result<Self, Error> {
        if !matches!(method, "SubscribeToTask" | "SendStreamingMessage") {
            return Err(Error::InvalidParams);
        }
        let user = identity.verify().map_err(map_error)?;
        let principal = principal(&user, &roles).map_err(map_error)?;
        RequestPolicy::new(&Verified(user), resources.as_ref(), &opa, &roles)
            .authorize(method, tenant)?;
        Ok(Self {
            identity: BoundIdentity {
                verifier: identity,
                principal,
                roles: roles.clone(),
            },
            resources,
            opa,
            roles,
        })
    }
}
impl<I: IdentityVerifier, R: ResourceResolver> TaskAccess for StreamPolicy<I, R> {
    fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
        // A stream grants no reusable write/execute authority, including when
        // its initiating method was SendStreamingMessage.
        if permission != "tasks:read" {
            return Err(AccessError::Forbidden);
        }
        let user = self.identity.verify()?;
        PolicyAccess {
            identity: &Verified(user),
            resources: self.resources.as_ref(),
            opa: &self.opa,
            roles: &self.roles,
        }
        .check(permission, id)
    }
}
pub(crate) fn principal(user: &Object, roles: &RoleConfig) -> Result<Object, AccessError> {
    let input = build_input(user, "tasks:read", &Object::new(), roles)
        .map_err(|_| AccessError::Unauthenticated)?;
    let Some(Value::Object(subject)) = input.get("user") else {
        return Err(AccessError::Unauthenticated);
    };
    let mut key = Object::new();
    for name in ["user_id", "tenant_id", "auth_source"] {
        let Some(Value::String(value)) = subject.get(name) else {
            return Err(AccessError::Unauthenticated);
        };
        if value.is_empty() {
            return Err(AccessError::Unauthenticated);
        }
        key.insert(name.into(), Value::String(value.clone()));
    }
    // Preserve identity-provider and workload provenance when supplied by the
    // verifier. Roles/scopes deliberately stay live and are rechecked by OPA.
    for name in ["issuer", "iss", "realm_name", "keycloak_sub", "spiffe_id"] {
        if let Some(value) = user.get(name) {
            key.insert(name.into(), value.clone());
        }
    }
    Ok(key)
}
fn map_error(error: AccessError) -> Error {
    match error {
        AccessError::Unauthenticated => Error::Unauthorized,
        AccessError::Forbidden => Error::Forbidden,
        AccessError::Unavailable => Error::Unavailable,
    }
}
