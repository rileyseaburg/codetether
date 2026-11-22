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
    /// One execution repository supplies both data and authoritative resource
    /// scope, preventing accidental wiring to a different task store.
    pub fn handle_execution<R: Repository + ResourceResolver>(
        &self,
        request: &Request,
        repository: &R,
        now: &Timestamp,
    ) -> Response {
        self.handle(request, |call, user| {
            let identity = Verified(user);
            let access = PolicyAccess {
                opa: self.opa,
                identity: &identity,
                resources: repository,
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
