//! Workspace binding for durable session recovery. Even administrators must
//! match the recorded tenant owner, mirroring workspace_session_access.py.
use crate::{
    json::{Object, Value},
    policy::{
        Opa, Rule,
        access::IdentityVerifier,
        input::{RoleConfig, build_input},
    },
    protocol::rpc::tasks::AccessError,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unauthenticated,
    Forbidden,
    NotFound,
    Unavailable,
}
impl From<AccessError> for Error {
    fn from(error: AccessError) -> Self {
        match error {
            AccessError::Unauthenticated => Self::Unauthenticated,
            AccessError::Forbidden => Self::Forbidden,
            AccessError::Unavailable => Self::Unavailable,
        }
    }
}
pub struct Workspace {
    pub id: String,
    pub tenant_id: Option<String>,
    pub path: Option<String>,
}
pub trait WorkspaceResolver {
    /// Must read authoritative storage, never caller-supplied ownership fields.
    fn resolve(&self, id: &str) -> Result<Option<Workspace>, Error>;
}
pub struct WorkspaceBinding {
    id: String,
    path: String,
}
impl WorkspaceBinding {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn to_value(&self) -> Value {
        Value::Object(Object::from([
            ("id".into(), Value::String(self.id.clone())),
            ("path".into(), Value::String(self.path.clone())),
        ]))
    }
}
/// The returned binding is request-scoped: callers must reauthorize later
/// requests and separately validate that any requested session belongs to it.
pub fn authorize_workspace(
    id: &str,
    identity: &impl IdentityVerifier,
    resolver: &impl WorkspaceResolver,
    opa: &Opa,
    roles: &RoleConfig,
) -> Result<WorkspaceBinding, Error> {
    let user = identity.verify()?;
    let base = build_input(&user, "sessions:write", &Object::new(), roles)
        .map_err(|_| Error::Unauthenticated)?;
    // Mirror the route's require_permission dependency before storage lookup.
    enforce(opa, &base)?;
    let workspace = resolver.resolve(id)?.ok_or(Error::NotFound)?;
    if workspace.id != id {
        return Err(Error::Unavailable);
    }
    let user_tenant = match user.get("tenant_id") {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => return Err(Error::Forbidden),
    };
    if workspace.tenant_id.as_ref().filter(|s| !s.is_empty()) != Some(user_tenant) {
        return Err(Error::Forbidden);
    }
    let resource = Object::from([("tenant_id".into(), Value::String(user_tenant.clone()))]);
    let scoped = build_input(&user, "sessions:write", &resource, roles)
        .map_err(|_| Error::Unauthenticated)?;
    enforce(opa, &scoped)?;
    let path = workspace
        .path
        .filter(|p| {
            p.chars()
                .any(|c| !(c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')))
        })
        .ok_or(Error::Unavailable)?;
    Ok(WorkspaceBinding {
        id: workspace.id,
        path,
    })
}
fn enforce(opa: &Opa, input: &Object) -> Result<(), Error> {
    match opa.evaluate(Rule::Access, input) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::Forbidden),
        Err(_) => Err(Error::Unavailable),
    }
}
