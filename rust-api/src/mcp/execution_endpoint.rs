//! Compose execution tools with resource authorization for the identity already
//! verified by MCP dispatch. No caller-provided TaskAccess can bypass this gate.
use super::{dispatch::Endpoint, task_tools::TaskTools};
use crate::{
    execution::repository::Repository,
    http::{Request, Response},
    json::Object,
    policy::access::{IdentityVerifier, PolicyAccess, ResourceResolver},
    protocol::rpc::tasks::AccessError,
    timestamp::Timestamp,
};

// Private and constructed only from Endpoint's verified user context.
struct Verified<'a>(&'a Object);
impl IdentityVerifier for Verified<'_> {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}
impl<I: IdentityVerifier> Endpoint<'_, I> {
    /// The resolver must read ownership from the execution store, not the A2A
    /// conversation-task store. Both adapters must refer to the same database.
    pub fn handle_execution<R: Repository, S: ResourceResolver>(
        &self,
        request: &Request,
        repository: &R,
        resources: &S,
        now: &Timestamp,
    ) -> Response {
        self.handle(request, |call, user| {
            let identity = Verified(user);
            let access = PolicyAccess {
                opa: self.opa,
                identity: &identity,
                resources,
                roles: self.roles,
            };
            TaskTools {
                tasks: repository,
                access: &access,
                now,
            }
            .invoke(call)
        })
    }
}
