//! One configured PR reconciliation tick for the application-owned worker.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, rows, text},
    forgejo_owner_runtime::{StartOptions, Step, StepOptions},
    forgejo_review_snapshot::Scope,
    forgejo_runtime::verified,
};
use crate::{
    forgejo::{client::Client, config::OwnerReview, publisher},
    http::Request,
    json::Value,
};
impl<A: Authenticate> Runtime<A> {
    pub(crate) fn tick_forgejo_owner(
        &self,
        job: &OwnerReview,
        job_execution: bool,
        client: &Client,
        credential: &Request,
    ) -> Result<Step, Error> {
        if client.repository() != job.repository {
            return Err(Error::Invalid);
        }
        let subject = verified(self, credential, &job.tenant)
            .map_err(|_| Error::Forbidden)?
            .get("user_id")
            .cloned()
            .ok_or(Error::Forbidden)?;
        let check = || {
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
        let current = || {
            let mut denied = None;
            let pr = client.pull_request(job.number, || {
                check().map_err(|e| {
                    denied = Some(e);
                    publisher::Error::Unavailable
                })
            });
            if let Some(e) = denied {
                return Err(e);
            }
            pr.map_err(|_| Error::Unavailable)
        };
        let pr = current()?;
        check()?;
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let older = rows(
            &mut c,
            "SELECT to_jsonb(t) FROM tasks t WHERE tenant_id=$1 AND workspace_id=$2 AND metadata->>'source'='forgejo-review-owner' AND metadata->>'review_owner'='true' AND metadata->>'repo'=$3 AND metadata->>'pr_number'=$4 AND status NOT IN ('completed','failed','cancelled') AND ($5::boolean OR metadata->>'pr_head_sha'!=$6) ORDER BY id LIMIT 129",
            &[
                Some(&job.tenant),
                Some(&job.workspace),
                Some(&job.repository),
                Some(&job.number.to_string()),
                Some(if pr.open { "false" } else { "true" }),
                Some(&pr.head_sha),
            ],
        )?;
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        if older.len() > 128 {
            return Err(Error::Conflict);
        }
        for old in older {
            let latest = current()?;
            if latest.head_sha != pr.head_sha || latest.open != pr.open {
                return Err(Error::Conflict);
            }
            let Some(Value::Object(m)) = old.get("metadata") else {
                return Err(Error::Invalid);
            };
            let attempt = match m.get("review_attempt") {
                None => 1,
                Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid)?,
                _ => return Err(Error::Invalid),
            };
            let scope = Scope {
                tenant: &job.tenant,
                owner: text(&old, "id")?.ok_or(Error::Invalid)?,
                repository: &job.repository,
                number: job.number,
                head: text(m, "pr_head_sha")?.ok_or(Error::Invalid)?,
            };
            self.cancel_forgejo_owner(&scope, &job.workspace, attempt, false, credential)?;
        }
        if !pr.open {
            check()?;
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            c.query("UPDATE forgejo_review_inbox SET consumed_at=NOW() WHERE (tenant_id,repository,payload_digest) IN (SELECT tenant_id,repository,payload_digest FROM forgejo_review_inbox r WHERE tenant_id=$1 AND repository=$2 AND pr_number=$3::bigint AND EXISTS(SELECT 1 FROM forgejo_review_enrollments e WHERE e.tenant_id=r.tenant_id AND e.repository=r.repository AND e.pr_number=r.pr_number AND e.workspace_id=$4) AND consumed_at IS NULL ORDER BY created_at,payload_digest LIMIT 100 FOR UPDATE)",
                &[Some(&job.tenant),Some(&job.repository),Some(&job.number.to_string()),Some(&job.workspace)]).map_err(|_|Error::Unavailable)?;
            check()?;
            command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
            return Ok(Step::Cancelled);
        }
        let created = self.ensure_forgejo_owner(
            client,
            &StartOptions {
                tenant: &job.tenant,
                workspace: &job.workspace,
                number: job.number,
                head: &pr.head_sha,
            },
            credential,
        )?;
        let scope = Scope {
            tenant: &job.tenant,
            owner: &created.task_id,
            repository: &job.repository,
            number: job.number,
            head: &pr.head_sha,
        };
        let required = crate::forgejo::retry_checks::required(
            &std::env::var("FORGEJO_AUTO_MERGE_REQUIRED_CHECKS").unwrap_or_default(),
            &job.repository,
        );
        self.queue_forgejo_ci_retry(&scope, client, &job.workspace, &required, credential)?;
        self.consume_forgejo_review_events(&scope, client, &job.workspace, credential)?;
        self.activate_forgejo_retry(&scope, client, &job.workspace, credential)?;
        check()?;
        let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
        command(&mut c, "BEGIN", Transaction::InTransaction)?;
        let row = one(
            &mut c,
            "SELECT metadata FROM tasks WHERE id=$1 AND tenant_id=$2",
            &[Some(&created.task_id), Some(&job.tenant)],
        )?
        .ok_or(Error::Conflict)?;
        let attempt = match row.get("review_attempt") {
            None => 1,
            Some(Value::Number(n)) => n.as_str().parse().map_err(|_| Error::Invalid)?,
            _ => return Err(Error::Invalid),
        };
        command(&mut c, "ROLLBACK", Transaction::Idle)?;
        self.advance_forgejo_owner(
            &scope,
            client,
            &StepOptions {
                job_execution,
                workspace: &job.workspace,
                worker: &job.worker,
                model: &job.model,
                attempt,
            },
            credential,
        )
    }
}
