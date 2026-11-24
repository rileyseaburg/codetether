//! Authenticated entry points for the durable issue intake and creation stages.
use super::{
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, text},
    forgejo_issue_inbox::{self, Binding},
    forgejo_issue_plans::{self, Target},
};
use crate::{
    forgejo::{
        issue_event::Event,
        issue_plan::Plan,
        task_creation::{Create, Created},
    },
    http::Request,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    protocol::rpc::tasks::AccessError,
};

// Keep subject/tenant validation and OPA evaluation on the same verified claims.
// A second authentication here could authorize a different principal after a
// rotating credential or verifier changed between calls.
struct Verified(Object);
impl IdentityVerifier for Verified {
    fn verify(&self) -> Result<Object, AccessError> {
        Ok(self.0.clone())
    }
}

impl<A: Authenticate> Runtime<A> {
    pub(super) fn issue_subject(&self, binding: &Binding<'_>, credential: &Request) -> Result<Value, Error> {
        super::forgejo_runtime::verified(self, credential, binding.tenant)
            .map_err(|_| Error::Forbidden)?
            .get("user_id")
            .cloned()
            .ok_or(Error::Forbidden)
    }

    pub(super) fn authorize_issue_workspace(
        &self,
        binding: &Binding<'_>,
        credential: &Request,
        subject: &Value,
        row: &Object,
    ) -> Result<(), Error> {
        let user = super::forgejo_runtime::verified(self, credential, binding.tenant)
            .map_err(|_| Error::Forbidden)?;
        validate_scope(binding, subject, &user, row)?;
        let workspace = self.authorize_rule_workspace(&Verified(user), binding.workspace)?;
        if !workspace.may_write() || workspace.tenant_id() != binding.tenant {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    /// Select an enrolled native workflow without treating a remote numeric ID
    /// as globally unique. Subject and workspace checks remain binding-specific.
    pub fn control_enrolled_forgejo_workflow(
        &self,
        bindings: &[Binding<'_>],
        control: &crate::forgejo::control::Control,
        credential: &Request,
    ) -> Result<super::forgejo_workflow_journal::Snapshot, Error> {
        let mut pinned = None;
        super::forgejo_native_controls::admit_enrolled(
            &self.database,
            bindings,
            control,
            |binding, row| {
                let subject = match &pinned {
                    Some(subject) => subject,
                    None => pinned.insert(self.issue_subject(binding, credential)?),
                };
                self.authorize_issue_workspace(binding, credential, subject, row)
            },
        )
    }

    /// Attach to an existing owner with independent grants for both workspaces.
    pub fn attach_forgejo_review_owner(
        &self,
        binding: &Binding<'_>,
        key: &str,
        target: &Target<'_>,
        owner_workspace: &str,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        let owner_binding = Binding {
            workspace: owner_workspace,
            ..*binding
        };
        super::forgejo_workflow_owner_attach::attach(
            &self.database,
            binding,
            key,
            target,
            owner_workspace,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
            |row| self.authorize_issue_workspace(&owner_binding, credential, &subject, row),
        )
    }

    /// Apply a verified signed control to a native issue or remediation workflow.
    pub fn control_native_forgejo_workflow(
        &self,
        binding: &Binding<'_>,
        control: &crate::forgejo::control::Control,
        credential: &Request,
    ) -> Result<super::forgejo_workflow_journal::Snapshot, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_native_controls::admit(&self.database, binding, control, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Admit one verified author-session run and its workflow event atomically.
    pub fn admit_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        request: &crate::forgejo::remediation::Request,
        target: &super::forgejo_remediation_creation::Target<'_>,
        now: &crate::timestamp::Timestamp,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_admission::Admitted, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_remediation_admission::admit(
            &self.database,
            binding,
            request,
            target,
            now,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    /// Create the remote remediation task with durable retry state.
    pub fn create_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        request: &crate::forgejo::remediation::Request,
        target: &super::forgejo_remediation_creation::Target<'_>,
        credential: &Request,
    ) -> Result<crate::forgejo::task_creation::Created, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_remediation_creation::deliver(
            &self.database,
            binding,
            request,
            target,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    /// Record fresh author evidence under the pinned service identity.
    pub fn verify_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        request: &crate::forgejo::remediation::Request,
        client: &crate::http::client::LocalClient,
        key: &crate::forgejo::remediation_provenance::Key<'_>,
        credential: &Request,
    ) -> Result<(), Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_remediation_verification::verify(
            &self.database,
            binding,
            request,
            client,
            key,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    /// Accept and create under one pinned principal, then initialize the native journal.
    pub fn submit_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        input: &crate::forgejo::remediation::Request,
        target: &super::forgejo_remediation_creation::Target<'_>,
        credential: &Request,
        expected_subject: &Value,
    ) -> Result<Created, Error> {
        let subject = self.issue_subject(binding, credential)?;
        if &subject != expected_subject {
            return Err(Error::Forbidden);
        }
        let mut authorize =
            |row: &Object| self.authorize_issue_workspace(binding, credential, &subject, row);
        super::forgejo_remediation_creation::submit(
            &self.database,
            binding,
            input,
            target,
            &mut authorize,
        )
    }

    /// Persist remediation claims without granting execution or verified provenance.
    pub fn accept_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        request: &crate::forgejo::remediation::Request,
        credential: &Request,
    ) -> Result<bool, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_remediation_inbox::accept(&self.database, binding, request, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Accept only independently verified signed events with operator-owned routing.
    pub fn accept_forgejo_issue(
        &self,
        binding: &Binding<'_>,
        event: &Event,
        credential: &Request,
    ) -> Result<bool, Error> {
        let subject = self.issue_subject(binding, credential)?;
        forgejo_issue_inbox::accept(&self.database, binding, event, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Freeze requirements and checkout identity for a previously accepted receipt.
    /// Gateway, clone URL and token must come from trusted integration configuration.
    pub fn resolve_forgejo_issue(
        &self,
        binding: &Binding<'_>,
        key: &str,
        target: &Target<'_>,
        credential: &Request,
    ) -> Result<Plan, Error> {
        let subject = self.issue_subject(binding, credential)?;
        forgejo_issue_plans::resolve(&self.database, binding, key, target, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Run a bounded page of confirmed native issue workflows.
    pub fn tick_forgejo_issue_workflows(
        &self,
        binding: &Binding<'_>,
        target: &Target<'_>,
        after: Option<&str>,
        now: &crate::timestamp::Timestamp,
        credential: &Request,
    ) -> Result<super::forgejo_workflow_scheduler::Report, Error> {
        self.tick_forgejo_issue_workflows_with_owners(binding, target, after, now, &[], credential)
    }

    /// Shared owner admission uses operator routing; resumption uses saved associations.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_forgejo_issue_workflows_with_owners(
        &self,
        binding: &Binding<'_>,
        target: &Target<'_>,
        after: Option<&str>,
        now: &crate::timestamp::Timestamp,
        owners: &[super::forgejo_workflow_scheduler::ReviewOwner<'_>],
        credential: &Request,
    ) -> Result<super::forgejo_workflow_scheduler::Report, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_workflow_scheduler::tick_with_owners(
            &self.database,
            binding,
            target,
            after,
            now,
            owners,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
            |row| {
                let workspace = text(row, "id")?.ok_or(Error::Forbidden)?;
                let owner_binding = Binding {
                    workspace,
                    ..*binding
                };
                self.authorize_issue_workspace(&owner_binding, credential, &subject, row)
            },
        )
    }

    pub fn tick_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        target: &super::forgejo_remediation_creation::Target<'_>,
        after: Option<&str>,
        now: &crate::timestamp::Timestamp,
        credential: &Request,
    ) -> Result<super::forgejo_remediation_scheduler::Report, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_remediation_scheduler::tick(
            &self.database,
            binding,
            target,
            after,
            now,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    /// Confirm terminal status and completion comment before closing the workflow.
    pub fn finalize_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        head: &str,
        target: &super::forgejo_remediation_creation::Target<'_>,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        let snapshot = super::forgejo_workflow_journal::advance_remediation(
            &self.database,
            binding,
            head,
            None,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )?;
        if !matches!(
            snapshot.state.phase(),
            crate::forgejo::workflow::Phase::Finalize { .. }
        ) {
            return Ok(super::forgejo_prepare_observation::Observed {
                snapshot,
                advanced: false,
            });
        }
        super::forgejo_finalization_status::deliver_remediation(
            &self.database,
            binding,
            head,
            target,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )?;
        super::forgejo_finalization_comment::deliver_remediation(
            &self.database,
            binding,
            head,
            target,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    pub fn expire_forgejo_remediation_stage(
        &self,
        binding: &Binding<'_>,
        head: &str,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_workflow_timer::expire_remediation_stage(
            &self.database,
            binding,
            head,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    pub fn expire_forgejo_remediation_retry(
        &self,
        binding: &Binding<'_>,
        head: &str,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_workflow_timer::expire_remediation_retry(
            &self.database,
            binding,
            head,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    /// Observe the admitted author-session task and its exact execution run.
    pub fn observe_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        head: &str,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_prepare_observation::observe_remediation(
            &self.database,
            binding,
            head,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    /// Cancel remediation only after the workflow requests cancellation and
    /// the exact run is unclaimed or already terminal.
    pub fn cancel_pending_forgejo_remediation(
        &self,
        binding: &Binding<'_>,
        head: &str,
        now: &crate::timestamp::Timestamp,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_prepare_observation::cancel_pending(
            &self.database,
            binding,
            head,
            crate::forgejo::workflow::Stage::Remediate,
            now,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }

    /// Observe the admitted code task/run and commit its terminal event.
    pub fn observe_forgejo_code(
        &self,
        binding: &Binding<'_>,
        key: &str,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_prepare_observation::observe_code(&self.database, binding, key, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Observe the admitted preparation task/run and commit its terminal event.
    pub fn observe_forgejo_preparation(
        &self,
        binding: &Binding<'_>,
        key: &str,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_observation::Observed, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_prepare_observation::observe(&self.database, binding, key, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Admit code work only after the saved preparation task/run completed.
    pub fn code_forgejo_issue(
        &self,
        binding: &Binding<'_>,
        key: &str,
        now: &crate::timestamp::Timestamp,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_admission::Admitted, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_prepare_admission::admit_code(&self.database, binding, key, now, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Admit the first clone task and its durable workflow event atomically.
    pub fn prepare_forgejo_issue(
        &self,
        binding: &Binding<'_>,
        key: &str,
        now: &crate::timestamp::Timestamp,
        credential: &Request,
    ) -> Result<super::forgejo_prepare_admission::Admitted, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_prepare_admission::admit(&self.database, binding, key, now, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Commit a trusted workflow event or recover the current durable phase.
    pub fn advance_forgejo_issue_workflow(
        &self,
        binding: &Binding<'_>,
        key: &str,
        delivery: Option<super::forgejo_workflow_journal::Delivery<'_>>,
        credential: &Request,
    ) -> Result<super::forgejo_workflow_journal::Snapshot, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_workflow_journal::advance(&self.database, binding, key, delivery, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Consume one due receipt, with durable backoff and cross-process ownership.
    pub fn consume_forgejo_issue(
        &self,
        binding: &Binding<'_>,
        target: &Target<'_>,
        credential: &Request,
    ) -> Result<super::forgejo_issue_consumer::Outcome, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_issue_consumer::consume_one(&self.database, binding, target, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Reconstruct and deliver one accepted issue receipt using its durable state.
    pub fn dispatch_forgejo_issue(
        &self,
        binding: &Binding<'_>,
        key: &str,
        target: &Target<'_>,
        credential: &Request,
    ) -> Result<Created, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_issue_dispatch::dispatch(&self.database, binding, key, target, |row| {
            self.authorize_issue_workspace(binding, credential, &subject, row)
        })
    }

    /// Deliver the exact saved-plan creation intent, reauthorizing retries and
    /// accepted receipts as well as every remote attempt. No automatic retry.
    pub fn create_forgejo_issue_task(
        &self,
        binding: &Binding<'_>,
        key: &str,
        target: &Target<'_>,
        request: &Create<'_>,
        credential: &Request,
    ) -> Result<Created, Error> {
        let subject = self.issue_subject(binding, credential)?;
        super::forgejo_task_creation::deliver(
            &self.database,
            binding,
            key,
            target.address,
            target.token,
            request,
            |row| self.authorize_issue_workspace(binding, credential, &subject, row),
        )
    }
}

fn validate_scope(
    binding: &Binding<'_>,
    subject: &Value,
    user: &Object,
    row: &Object,
) -> Result<(), Error> {
    if user.get("user_id") != Some(subject)
        || text(user, "tenant_id")? != Some(binding.tenant)
        || text(row, "id")? != Some(binding.workspace)
        || text(row, "tenant_id")? != Some(binding.tenant)
    {
        return Err(Error::Forbidden);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_rejects_identity_and_workspace_changes() {
        let binding = Binding {
            tenant: "t",
            repository: "o/r",
            workspace: "w",
            worker: "agent",
            model: "model",
        };
        let subject = Value::String("service".into());
        let user = Object::from([
            ("user_id".into(), subject.clone()),
            ("tenant_id".into(), Value::String("t".into())),
        ]);
        let row = Object::from([
            ("id".into(), Value::String("w".into())),
            ("tenant_id".into(), Value::String("t".into())),
        ]);
        assert_eq!(validate_scope(&binding, &subject, &user, &row), Ok(()));
        for field in ["user_id", "tenant_id"] {
            let mut changed = user.clone();
            changed.insert(field.into(), Value::String("other".into()));
            assert_eq!(
                validate_scope(&binding, &subject, &changed, &row),
                Err(Error::Forbidden)
            );
        }
        for field in ["id", "tenant_id"] {
            let mut changed = row.clone();
            changed.insert(field.into(), Value::String("other".into()));
            assert_eq!(
                validate_scope(&binding, &subject, &user, &changed),
                Err(Error::Forbidden)
            );
        }
    }
}
