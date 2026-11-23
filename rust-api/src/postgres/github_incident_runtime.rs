//! One authenticated incident reconciliation. The service host supplies the
//! trusted repository binding, installation token and caller credential.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_incident_plan, github_incident_reports, github_issue_publish,
    github_publish::{self, Gateway},
};
use crate::{
    github::{
        client::Client,
        incident::{Action, Plan},
        incident_search,
        issue_create::Issue,
    },
    http::Request,
    json::Object,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Draft,
    Issue(github_issue_publish::Outcome),
    Comment(github_publish::Outcome),
}
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub report_id: String,
    pub plan: Plan,
    pub outcome: Outcome,
}
impl<A: Authenticate> Runtime<A> {
    pub fn reconcile_github_incident(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        request_id: &str,
        request: &Object,
        credential: &Request,
    ) -> Result<Report, Error> {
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
        }
        let authorize = |workspace: &Object| {
            self.authorize_github_workspace(binding, credential, subject, workspace)
        };
        let admitted = github_incident_reports::admit(
            &self.database,
            binding,
            request_id,
            request,
            authorize,
        )?;
        let report_id = admitted.report_id;
        let plan = match github_incident_plan::resolve(
            &self.database,
            binding,
            &report_id,
            None,
            authorize,
        )? {
            Some(plan) => plan,
            None => {
                let now = || Timestamp::now_naive_utc().map_err(|_| Error::Unavailable);
                let client = Client::new(
                    gateway.address,
                    gateway
                        .token
                        .bearer(&now()?)
                        .map_err(|_| Error::Unavailable)?,
                    binding.repository,
                )
                .map_err(|_| Error::Invalid)?;
                let mut gate_error = None;
                let snapshot=client.incident_snapshot(&admitted.incident,||{
                    let check=||{
                        gateway.token.bearer(&now()?).map_err(|_|Error::Unavailable)?;
                        let mut c=self.database.connect().map_err(|_|Error::Unavailable)?;
                        command(&mut c,"BEGIN",Transaction::InTransaction)?;
                        c.query("SET LOCAL lock_timeout='5s'",&[]).map_err(|_|Error::Unavailable)?;
                        let workspace=one(&mut c,"SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",&[Some(binding.workspace),Some(binding.tenant)])?.ok_or(Error::Forbidden)?;
                        authorize(&workspace)?;
                        command(&mut c,"COMMIT",Transaction::Idle)
                    };
                    check().map_err(|e|{gate_error=Some(e);incident_search::Error::Forbidden})
                });
                if let Some(error) = gate_error {
                    return Err(error);
                }
                let snapshot = snapshot.map_err(|e| match e {
                    incident_search::Error::Invalid | incident_search::Error::Plan(_) => {
                        Error::Invalid
                    }
                    incident_search::Error::Forbidden => Error::Forbidden,
                    _ => Error::Unavailable,
                })?;
                github_incident_plan::resolve(
                    &self.database,
                    binding,
                    &report_id,
                    Some(&snapshot),
                    authorize,
                )?
                .ok_or(Error::Unavailable)?
            }
        };
        let check_current = || {
            let current = github_incident_plan::resolve(
                &self.database,
                binding,
                &report_id,
                None,
                authorize,
            )?
            .ok_or(Error::Conflict)?;
            if current != plan {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        let operation = format!("incident:{report_id}");
        let outcome = match plan.action {
            Action::Draft => {
                check_current()?;
                Outcome::Draft
            }
            Action::Create => Outcome::Issue(self.publish_github_issue_checked(
                binding,
                gateway,
                &github_issue_publish::Message {
                    operation: &operation,
                    publication: Issue {
                        title: &plan.title,
                        body: &plan.body,
                        labels: &plan.labels,
                    },
                },
                credential,
                check_current,
            )?),
            Action::Comment { number } => Outcome::Comment(self.publish_github_comment_guarded(
                binding,
                gateway,
                &github_publish::Message {
                    operation: &operation,
                    number,
                    body: &plan.body,
                },
                credential,
                None,
                check_current,
            )?),
        };
        Ok(Report {
            report_id,
            plan,
            outcome,
        })
    }
}
