//! Bounded fair discovery of approved reviews awaiting merge evaluation.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, rows, text},
    github_inbox::Binding,
    github_merge_execute::Outcome,
    github_publish::Gateway,
    github_review_completed,
    usage::Config,
};
use crate::{http::Request, json::Object, policy::access::IdentityVerifier};
#[derive(Debug, PartialEq, Eq)]
pub struct Pending {
    pub review_task: String,
    pub number: u64,
}
pub fn pending(
    config: &Config,
    binding: &Binding<'_>,
    limit: u32,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Vec<Pending>, Error> {
    if !(1..=32).contains(&limit) {
        return Err(Error::Invalid);
    }
    let mut c = config.connect().map_err(|_| Error::Unavailable)?;
    command(&mut c, "BEGIN", Transaction::InTransaction)?;
    c.query("SET LOCAL lock_timeout='5s'", &[])
        .map_err(|_| Error::Unavailable)?;
    let workspace = one(
        &mut c,
        "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
        &[Some(binding.workspace), Some(binding.tenant)],
    )?
    .ok_or(Error::Forbidden)?;
    authorize(&workspace)?;
    let records = rows(
        &mut c,
        include_str!("../../sql/github_pending_merges.sql"),
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
            Some(&limit.to_string()),
        ],
    )?;
    let mut tasks = Vec::new();
    for record in records {
        let task = text(&record, "task")?.ok_or(Error::Invalid)?;
        one(&mut c,"WITH updated AS (UPDATE github_review_admissions SET last_merge_check_at=clock_timestamp() WHERE tenant_id=$1 AND task_id=$2 RETURNING task_id) SELECT to_jsonb(updated) FROM updated",&[Some(binding.tenant),Some(task)])?.ok_or(Error::Unavailable)?;
        let candidate = github_review_completed::completed(&record, binding)?;
        if candidate.publication.verdict == Some("APPROVED")
            && crate::github::merge_plan::explicit_approval(text(&record, "result")?.unwrap_or(""))
            && text(&record, "published_body")? == Some(&candidate.publication.body)
        {
            tasks.push(Pending {
                review_task: candidate.task,
                number: candidate.number,
            });
        }
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(tasks)
}
#[derive(Debug)]
pub struct Processed {
    pub review_task: String,
    pub result: Result<Outcome, Error>,
}
impl<A: Authenticate> Runtime<A> {
    pub fn process_github_merges(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        credential: &Request,
        limit: u32,
    ) -> Result<Vec<Processed>, Error> {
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
        let tasks = pending(&self.database, binding, limit, |w| {
            self.authorize_github_workspace(binding, credential, subject, w)
        })?;
        Ok(tasks
            .into_iter()
            .map(|pending| {
                let review_task = pending.review_task;
                let result = self.merge_github_review(
                    binding,
                    gateway,
                    &review_task,
                    pending.number,
                    credential,
                );
                Processed {
                    review_task,
                    result,
                }
            })
            .collect())
    }
}
