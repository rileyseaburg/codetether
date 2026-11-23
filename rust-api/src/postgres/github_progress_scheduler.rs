//! Bounded fair discovery. A scan is only a hint; publication reloads and
//! authorizes current task state, and the durable ledger fences duplicate sends.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, rows, text},
    github_inbox::Binding,
    github_publish::Gateway,
    github_publish::Outcome,
    usage::Config,
};
use crate::{http::Request, json::Object, policy::access::IdentityVerifier};
pub fn pending(
    config: &Config,
    binding: &Binding<'_>,
    limit: u32,
    interval_seconds: u32,
    now: &crate::timestamp::Timestamp,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Vec<String>, Error> {
    if !(1..=32).contains(&limit) {
        return Err(Error::Invalid);
    }
    let window = super::github_progress::window(interval_seconds, now)?.to_string();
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
    let installation = binding.installation.to_string();
    let records = rows(
        &mut c,
        include_str!("../../sql/github_pending_progress.sql"),
        &[
            Some(binding.tenant),
            Some(&installation),
            Some(binding.repository),
            Some(binding.workspace),
            Some(binding.worker),
            Some(binding.model),
            Some(&limit.to_string()),
            Some(&window),
        ],
    )?;
    let mut tasks = Vec::new();
    for record in records {
        let task = text(&record, "task")?.ok_or(Error::Invalid)?;
        let operation = text(&record, "operation")?.ok_or(Error::Invalid)?;
        one(&mut c,"WITH updated AS (INSERT INTO github_status_scan(tenant_id,installation_id,repository,operation) VALUES($1,$2::bigint,$3,$4) ON CONFLICT(tenant_id,installation_id,repository,operation) DO UPDATE SET checked_at=clock_timestamp() RETURNING operation) SELECT to_jsonb(updated) FROM updated",&[Some(binding.tenant),Some(&installation),Some(binding.repository),Some(operation)])?.ok_or(Error::Unavailable)?;
        tasks.push(task.into());
    }
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(tasks)
}
#[derive(Debug)]
pub struct Processed {
    pub task: String,
    pub result: Result<Outcome, Error>,
}
impl<A: Authenticate> Runtime<A> {
    pub fn process_github_progress_comments(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        credential: &Request,
        interval_seconds: u32,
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
        let now = crate::timestamp::Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let tasks = pending(
            &self.database,
            binding,
            limit,
            interval_seconds,
            &now,
            |w| self.authorize_github_workspace(binding, credential, subject, w),
        )?;
        Ok(tasks
            .into_iter()
            .map(|task| {
                let result = self.report_github_task_progress(
                    binding,
                    gateway,
                    &task,
                    interval_seconds,
                    credential,
                );
                Processed { task, result }
            })
            .collect())
    }
}
