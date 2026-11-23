//! Service-authenticated GitHub admission; not a public HTTP task-creation route.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, text},
    github_admission::{self, Admitted},
    github_inbox::Binding,
};
use crate::{
    github::checkout::Checkout, http::Request, policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
impl<A: Authenticate> Runtime<A> {
    /// The binding and fetched checkout must come from the configured integration.
    /// Revalidates automation/task permissions and the locked workspace at commit.
    pub fn admit_github_task(
        &self,
        binding: &Binding<'_>,
        digest: &str,
        checkout: &Checkout,
        credential: &Request,
        now: &Timestamp,
    ) -> Result<Admitted, Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?
            .filter(|s| !s.is_empty())
            .ok_or(Error::Forbidden)?;
        if text(&user, "tenant_id")? != Some(binding.tenant) {
            return Err(Error::Forbidden);
        };
        github_admission::admit(
            &self.database,
            binding,
            digest,
            checkout,
            now,
            |workspace| self.authorize_github_workspace(binding, credential, subject, workspace),
        )
    }
    pub(super) fn authorize_github_workspace(
        &self,
        binding: &Binding<'_>,
        credential: &Request,
        subject: &str,
        workspace: &crate::json::Object,
    ) -> Result<(), Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let current = identity.verify().map_err(|_| Error::Forbidden)?;
        if text(&current, "user_id")? != Some(subject)
            || text(&current, "tenant_id")? != Some(binding.tenant)
        {
            return Err(Error::Forbidden);
        };
        let scope = self.authorize_rule_workspace(&identity, binding.workspace)?;
        if !scope.may_write()
            || scope.tenant_id() != binding.tenant
            || text(workspace, "id")? != Some(binding.workspace)
            || text(workspace, "tenant_id")? != Some(binding.tenant)
            || text(workspace, "path")? != Some(scope.path())
        {
            return Err(Error::Forbidden);
        };
        Ok(())
    }
    pub fn pending_github_tasks(
        &self,
        binding: &Binding<'_>,
        credential: &Request,
        limit: u32,
    ) -> Result<Vec<super::github_pending::Pending>, Error> {
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| Error::Forbidden)?;
        let user = identity.verify().map_err(|_| Error::Forbidden)?;
        let subject = text(&user, "user_id")?
            .filter(|s| !s.is_empty())
            .ok_or(Error::Forbidden)?;
        if text(&user, "tenant_id")? != Some(binding.tenant) {
            return Err(Error::Forbidden);
        };
        super::github_pending::list(&self.database, binding, limit, |workspace| {
            self.authorize_github_workspace(binding, credential, subject, workspace)
        })
    }
}
