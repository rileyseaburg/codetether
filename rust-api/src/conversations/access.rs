//! Workspace binding for durable session recovery. Even administrators must
//! match the recorded tenant owner. The native session-access route uses this binding.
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
    tenant: String,
    may_write: bool,
    may_read: bool,
}
/// Ownership fields from an authoritative session record, not a history payload.
pub struct SessionResource {
    pub id: String,
    pub workspace_id: String,
    pub tenant_id: Option<String>,
}
pub trait SessionResolver {
    /// Scope the lookup by the supplied authenticated tenant and workspace.
    /// Implementations must distinguish missing records from storage failures.
    fn resolve_session(
        &self,
        tenant: &str,
        workspace: &str,
        session: &str,
    ) -> Result<Option<SessionResource>, Error>;
}
/// A request-scoped session/workspace association verified before history access.
pub struct SessionBinding<'a> {
    workspace: &'a WorkspaceBinding,
    id: String,
}
impl SessionBinding<'_> {
    pub fn may_read(&self) -> bool {
        self.workspace.may_read
    }
    pub fn may_write(&self) -> bool {
        self.workspace.may_write
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn workspace(&self) -> &WorkspaceBinding {
        self.workspace
    }
}

impl WorkspaceBinding {
    pub fn may_read(&self) -> bool {
        self.may_read
    }
    pub fn may_write(&self) -> bool {
        self.may_write
    }
    pub fn bind_session(
        &self,
        id: &str,
        resolver: &impl SessionResolver,
    ) -> Result<SessionBinding<'_>, Error> {
        if id.is_empty() {
            return Err(Error::NotFound);
        }
        let session = resolver
            .resolve_session(&self.tenant, &self.id, id)?
            .ok_or(Error::NotFound)?;
        if session.id != id {
            return Err(Error::Unavailable);
        }
        if session.workspace_id != self.id {
            return Err(Error::Forbidden);
        }
        // Legacy rows can omit tenant_id: their recorded workspace ownership
        // still binds them to the already-authorized tenant. A conflicting or
        // empty explicit tenant is never accepted.
        if session
            .tenant_id
            .as_ref()
            .is_some_and(|tenant| tenant != &self.tenant)
        {
            return Err(Error::Forbidden);
        }
        Ok(SessionBinding {
            workspace: self,
            id: session.id,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    /// Verified tenant context for scoped persistence adapters.
    pub fn tenant_id(&self) -> &str {
        &self.tenant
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
    authorize(id, identity, resolver, opa, roles, true)
}
/// Read-only history access. The returned binding cannot authorize mutation.
pub fn authorize_history_workspace(
    id: &str,
    identity: &impl IdentityVerifier,
    resolver: &impl WorkspaceResolver,
    opa: &Opa,
    roles: &RoleConfig,
) -> Result<WorkspaceBinding, Error> {
    authorize(id, identity, resolver, opa, roles, false)
}
fn authorize(
    id: &str,
    identity: &impl IdentityVerifier,
    resolver: &impl WorkspaceResolver,
    opa: &Opa,
    roles: &RoleConfig,
    may_write: bool,
) -> Result<WorkspaceBinding, Error> {
    let permission = if may_write {
        "sessions:write"
    } else {
        "sessions:read"
    };
    let user = identity.verify()?;
    let base = build_input(&user, permission, &Object::new(), roles)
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
    let scoped =
        build_input(&user, permission, &resource, roles).map_err(|_| Error::Unauthenticated)?;
    enforce(opa, &scoped)?;
    // sessions:write does not imply sessions:read for scoped API keys.
    let may_read = if may_write {
        let read = build_input(&user, "sessions:read", &resource, roles)
            .map_err(|_| Error::Unauthenticated)?;
        opa.evaluate(Rule::Access, &read)
            .map_err(|_| Error::Unavailable)?
    } else {
        true
    };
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
        tenant: user_tenant.clone(),
        may_write,
        may_read,
    })
}
fn enforce(opa: &Opa, input: &Object) -> Result<(), Error> {
    match opa.evaluate(Rule::Access, input) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::Forbidden),
        Err(_) => Err(Error::Unavailable),
    }
}

/// Internal system automation only. Unlike user session access, a live global
/// admin may act across tenants. The expected tenant comes from authoritative
/// event storage; the resolver must confirm the workspace still belongs to it.
pub(crate) fn authorize_system_automation_workspace(
    id:&str,tenant:&str,identity:&impl IdentityVerifier,resolver:&impl WorkspaceResolver,opa:&Opa,roles:&RoleConfig,
)->Result<WorkspaceBinding,Error>{
    let user=identity.verify()?;
    let global=Object::from([("tenant_id".into(),Value::Null)]);
    enforce(opa,&build_input(&user,"admin:access",&global,roles).map_err(|_|Error::Unauthenticated)?)?;
    let workspace=resolver.resolve(id)?.ok_or(Error::NotFound)?;
    if workspace.id!=id || tenant.is_empty() || workspace.tenant_id.as_deref()!=Some(tenant){return Err(Error::Forbidden);}
    let resource=Object::from([("tenant_id".into(),Value::String(tenant.into()))]);
    for permission in ["automation:write","tasks:write","sessions:write"] {
        enforce(opa,&build_input(&user,permission,&resource,roles).map_err(|_|Error::Unauthenticated)?)?;
    }
    let path=workspace.path.filter(|p|!p.trim().is_empty()).ok_or(Error::Unavailable)?;
    Ok(WorkspaceBinding{id:workspace.id,path,tenant:tenant.into(),may_write:true,may_read:false})
}
