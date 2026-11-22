//! Request-scoped task authorization. Production verifier/resolver adapters are
//! required; neither raw request claims nor task metadata are trusted here.
use super::{
    Opa, Rule,
    input::{RoleConfig, build_input},
};
use crate::{
    json::{Object, Value},
    protocol::rpc::tasks::{AccessError, TaskAccess},
};

/// Must cryptographically verify credentials and return normalized app context.
/// Unverified JWT decoding or forwarding client JSON does not satisfy this trait.
pub trait IdentityVerifier {
    fn verify(&self) -> Result<Object, AccessError>;
}
/// Global scope must be an explicit storage decision, never a missing lookup.
pub enum ResourceScope {
    Tenant(String),
    Global,
}
pub struct TaskResource {
    pub id: String,
    pub scope: ResourceScope,
    pub owner_id: Option<String>,
}
/// Resolve ownership/scope from authoritative storage. Missing or inaccessible
/// resources must return an error rather than an empty permissive context.
pub trait ResourceResolver {
    fn resolve(&self, id: &str) -> Result<TaskResource, AccessError>;
}
pub struct PolicyAccess<'a, I: IdentityVerifier, R: ResourceResolver> {
    pub opa: &'a Opa,
    pub identity: &'a I,
    pub resources: &'a R,
    pub roles: &'a RoleConfig,
}
impl<I: IdentityVerifier, R: ResourceResolver> TaskAccess for PolicyAccess<'_, I, R> {
    fn check(&self, permission: &str, id: &str) -> Result<(), AccessError> {
        let user = self.identity.verify()?;
        // Reject malformed identity before performing any resource lookup.
        build_input(&user, permission, &Object::new(), self.roles)
            .map_err(|_| AccessError::Unauthenticated)?;
        let resource = self.resources.resolve(id)?;
        if resource.id != id {
            return Err(AccessError::Unavailable);
        }
        let tenant = match resource.scope {
            ResourceScope::Tenant(tenant) if !tenant.is_empty() => Value::String(tenant),
            ResourceScope::Tenant(_) => return Err(AccessError::Unavailable),
            ResourceScope::Global => Value::Null,
        };
        let context = Object::from([
            ("type".into(), Value::String("task".into())),
            ("id".into(), Value::String(resource.id)),
            ("tenant_id".into(), tenant),
            (
                "owner_id".into(),
                resource.owner_id.map(Value::String).unwrap_or(Value::Null),
            ),
        ]);
        let input = build_input(&user, permission, &context, self.roles)
            .map_err(|_| AccessError::Unauthenticated)?;
        match self.opa.evaluate(Rule::Access, &input) {
            Ok(true) => Ok(()),
            Ok(false) => Err(AccessError::Forbidden),
            Err(_) => Err(AccessError::Unavailable),
        }
    }
}
