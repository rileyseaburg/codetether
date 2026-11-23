//! Bounded keyset scan of durable PR enrollments under an operator binding.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, rows, text},
    forgejo_runtime::verified,
};
use crate::{
    forgejo::config::{OwnerReview, ReviewRepository},
    http::Request,
    json::Value,
};
impl<A: Authenticate> Runtime<A> {
    pub(crate) fn forgejo_enrollments(
        &self,
        binding: &ReviewRepository,
        after: u64,
        credential: &Request,
    ) -> Result<Vec<OwnerReview>, Error> {
        let subject = verified(self, credential, &binding.tenant)
            .map_err(|_| Error::Forbidden)?
            .get("user_id")
            .cloned()
            .ok_or(Error::Forbidden)?;
        let check = || {
            let user = verified(self, credential, &binding.tenant).map_err(|_| Error::Forbidden)?;
            if user.get("user_id") != Some(&subject) {
                return Err(Error::Forbidden);
            }
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let workspace = self.authorize_rule_workspace(&identity, &binding.workspace)?;
            if !workspace.may_write() || workspace.tenant_id() != binding.tenant {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        check()?;
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let records = rows(
            &mut c,
            "SELECT to_jsonb(e) FROM forgejo_review_enrollments e WHERE tenant_id=$1 AND repository=$2 AND workspace_id=$3 AND worker=$4 AND model=$5 AND pr_number>$6::bigint ORDER BY pr_number LIMIT 50",
            &[
                Some(&binding.tenant),
                Some(&binding.repository),
                Some(&binding.workspace),
                Some(&binding.worker),
                Some(&binding.model),
                Some(&after.to_string()),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        let mut jobs = Vec::new();
        for row in records {
            let Some(Value::Number(n)) = row.get("pr_number") else {
                return Err(Error::Invalid);
            };
            let number = n.as_str().parse().map_err(|_| Error::Invalid)?;
            // Values used for routing are operator-owned, never copied from an event.
            if text(&row, "tenant_id")? != Some(&binding.tenant) {
                return Err(Error::Forbidden);
            }
            jobs.push(OwnerReview {
                tenant: binding.tenant.clone(),
                workspace: binding.workspace.clone(),
                repository: binding.repository.clone(),
                worker: binding.worker.clone(),
                model: binding.model.clone(),
                number,
            });
        }
        check()?;
        Ok(jobs)
    }
}
