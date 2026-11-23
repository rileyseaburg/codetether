//! Scheduled repair admission, cancellation and reconciliation for an operator PR binding.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, rows, text},
    forgejo_recovery_runtime::{Outcome, Target},
    forgejo_review_snapshot::Scope,
    forgejo_runtime::verified,
};
use crate::{
    forgejo::{client::Client, config::OwnerReview},
    http::Request,
    json::Value,
};
impl<A: Authenticate> Runtime<A> {
    pub(crate) fn tick_forgejo_recoveries(
        &self,
        job: &OwnerReview,
        client: &Client,
        api_base: &str,
        token: &str,
        credential: &Request,
    ) -> Result<(), Error> {
        if client.repository() != job.repository {
            return Err(Error::Invalid);
        }
        let subject = verified(self, credential, &job.tenant)
            .map_err(|_| Error::Forbidden)?
            .get("user_id")
            .cloned()
            .ok_or(Error::Forbidden)?;
        let check = || -> Result<(), Error> {
            let user = verified(self, credential, &job.tenant).map_err(|_| Error::Forbidden)?;
            if user.get("user_id") != Some(&subject) {
                return Err(Error::Forbidden);
            }
            let identity = self
                .authentication
                .authenticate(credential)
                .map_err(|_| Error::Forbidden)?;
            let bound = self.authorize_rule_workspace(&identity, &job.workspace)?;
            if !bound.may_write() || bound.tenant_id() != job.tenant {
                return Err(Error::Forbidden);
            }
            Ok(())
        };
        check()?;
        let target = Target {
            address: client.address(),
            api_base,
            model: &job.model,
        };
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let pending = rows(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t JOIN tasks o ON o.id=t.metadata->>'review_owner_id' AND o.tenant_id=t.tenant_id WHERE t.tenant_id=$1 AND o.workspace_id=$2 AND o.metadata->>'source'='forgejo-review-owner' AND o.metadata->>'repo'=$3 AND o.metadata->>'pr_number'=$4 AND t.metadata->>'source'='forgejo-webhook' AND t.metadata->>'workflow_stage'='review_recovery' AND t.metadata->>'repo'=$3 AND t.metadata->>'pr_number'=$4 AND NOT EXISTS(SELECT 1 FROM forgejo_recovery_outcomes r WHERE r.tenant_id=t.tenant_id AND r.task_id=t.id) ORDER BY t.created_at,t.id LIMIT 129",
            &[
                Some(&job.tenant),
                Some(&job.workspace),
                Some(&job.repository),
                Some(&job.number.to_string()),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        if pending.len() > 128 {
            return Err(Error::Conflict);
        }
        let required = crate::forgejo::retry_checks::required(
            &std::env::var("FORGEJO_AUTO_MERGE_REQUIRED_CHECKS").unwrap_or_default(),
            &job.repository,
        );
        let mut deferred = None;
        for task in pending {
            // Loss of the job's identity or workspace access stops the whole
            // scan; a single repair's conflict must not starve its siblings.
            check()?;
            let result = (|| -> Result<(), Error> {
                let Some(Value::Object(meta)) = task.get("metadata") else {
                    return Err(Error::Invalid);
                };
                let scope = Scope {
                    tenant: &job.tenant,
                    repository: &job.repository,
                    number: job.number,
                    owner: text(meta, "review_owner_id")?.ok_or(Error::Invalid)?,
                    head: text(meta, "pr_head_sha")?.ok_or(Error::Invalid)?,
                };
                let id = text(&task, "id")?.ok_or(Error::Invalid)?;
                if self.watch_forgejo_recovery(&scope, id, &target, token, credential)?
                    == Some(false)
                {
                    // Keep the outcome absent until notification succeeds,
                    // ensuring the next scan retries the committed cancellation.
                    return Ok(());
                }
                self.reconcile_forgejo_recovery(&scope, id, &target, token, &required, credential)?;
                Ok(())
            })();
            if let Err(error) = result {
                deferred.get_or_insert(error);
            }
        }
        if let Some(error) = deferred {
            // Existing work has been serviced, but do not admit another writer
            // while part of this PR's recovery history remains unresolved.
            return Err(error);
        }
        // A stale failed owner must never start another writer on a newer head.
        let mut denied = None;
        let current = client.pull_request(job.number, || {
            check().map_err(|e| {
                denied = Some(e);
                crate::forgejo::publisher::Error::Unavailable
            })
        });
        if let Some(e) = denied {
            return Err(e);
        }
        let pr = current.map_err(|_| Error::Unavailable)?;
        if !pr.open {
            return Ok(());
        }
        check()?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let owners = rows(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND workspace_id=$2 AND metadata->>'source'='forgejo-review-owner' AND metadata->>'review_owner'='true' AND metadata->>'repo'=$3 AND metadata->>'pr_number'=$4 AND metadata->>'pr_head_sha'=$5 AND status IN ('completed','failed') ORDER BY created_at DESC,id DESC LIMIT 2",
            &[
                Some(&job.tenant),
                Some(&job.workspace),
                Some(&job.repository),
                Some(&job.number.to_string()),
                Some(&pr.head_sha),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        if owners.len() > 1 {
            return Err(Error::Conflict);
        }
        if let Some(owner) = owners.first() {
            check()?;
            let scope = Scope {
                tenant: &job.tenant,
                repository: &job.repository,
                number: job.number,
                head: &pr.head_sha,
                owner: text(owner, "id")?.ok_or(Error::Invalid)?,
            };
            if let Outcome::Dispatched(result) =
                self.start_forgejo_recovery(&scope, &target, token, credential)?
                && !result.notified
            {
                eprintln!("Forgejo recovery committed; worker notification deferred");
            }
        }
        Ok(())
    }
}
