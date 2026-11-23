//! Periodic issue progress bound to immutable native admissions. One attempt per
//! configured UTC window and task run; checkpoints cannot redirect the comment.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_publish::{Gateway, Message, Outcome},
    github_status_task::admission_snapshot,
    usage::Config,
};
use crate::{
    github::progress_comment,
    http::Request,
    json::{Object, Value},
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
#[derive(Debug, PartialEq, Eq)]
pub struct Prepared {
    pub operation: String,
    pub number: u64,
    pub body: String,
}
pub(super) fn window(interval_seconds: u32, now: &Timestamp) -> Result<i128, Error> {
    if !(60..=3600).contains(&interval_seconds) {
        return Err(Error::Invalid);
    }
    let epoch = Timestamp::from_epoch_seconds(0.0).map_err(|_| Error::Invalid)?;
    let elapsed = now.elapsed_utc_micros(&epoch);
    if elapsed < 0 {
        return Err(Error::Invalid);
    }
    Ok(elapsed / (i128::from(interval_seconds) * 1_000_000))
}
pub fn prepare(
    config: &Config,
    binding: &Binding<'_>,
    task: &str,
    interval_seconds: u32,
    now: &Timestamp,
    authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Prepared, Error> {
    if !(60..=3600).contains(&interval_seconds) {
        return Err(Error::Invalid);
    }
    let snapshot = admission_snapshot(config, binding, task, authorize)?;
    if text(&snapshot.task, "status")? != Some("running")
        || text(&snapshot.run, "status")? != Some("running")
    {
        return Err(Error::Conflict);
    }
    let number = ["pr_number", "issue_number"]
        .iter()
        .find_map(|key| snapshot.metadata.get(*key).filter(|v| **v != Value::Null))
        .ok_or(Error::Invalid)?;
    let Value::Number(number) = number else {
        return Err(Error::Invalid);
    };
    let number = number
        .as_str()
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0 && *v <= i64::MAX as u64)
        .ok_or(Error::Invalid)?;
    let run = text(&snapshot.run, "id")?.ok_or(Error::Invalid)?;
    let window = window(interval_seconds, now)?;
    let body = progress_comment::from_run(task, &snapshot.run, now).map_err(|_| Error::Invalid)?;
    Ok(Prepared {
        operation: format!("progress:{task}:{run}:{window}"),
        number,
        body,
    })
}
fn recorded(
    config: &Config,
    binding: &Binding<'_>,
    prepared: &Prepared,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<String>, Error> {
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
    let row = one(
        &mut c,
        "SELECT to_jsonb(p) FROM github_comment_publications p WHERE tenant_id=$1 AND installation_id=$2::bigint AND repository=$3 AND operation=$4 FOR SHARE",
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(&prepared.operation),
        ],
    )?;
    let result = if let Some(row) = row {
        for (key, expected) in [
            ("workspace_id", binding.workspace),
            ("worker", binding.worker),
            ("model", binding.model),
        ] {
            if text(&row, key)? != Some(expected) {
                return Err(Error::Conflict);
            }
        }
        if row.get("issue_number") != Some(&Value::from(prepared.number)) {
            return Err(Error::Conflict);
        }
        // A changed checkpoint within the same window waits for the next one;
        // it cannot turn a recorded attempt into a new POST.
        Some(text(&row, "state")?.ok_or(Error::Invalid)?.into())
    } else {
        None
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
impl<A: Authenticate> Runtime<A> {
    pub fn report_github_task_progress(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
        task: &str,
        interval_seconds: u32,
        credential: &Request,
    ) -> Result<Outcome, Error> {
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
        let now = Timestamp::now_naive_utc().map_err(|_| Error::Unavailable)?;
        let load = || {
            prepare(&self.database, binding, task, interval_seconds, &now, |w| {
                self.authorize_github_workspace(binding, credential, subject, w)
            })
        };
        let prepared = load()?;
        if let Some(state) = recorded(&self.database, binding, &prepared, |w| {
            self.authorize_github_workspace(binding, credential, subject, w)
        })? {
            return Ok(Outcome::Existing(state));
        }
        self.publish_github_comment_guarded(
            binding,
            gateway,
            &Message {
                operation: &prepared.operation,
                number: prepared.number,
                body: &prepared.body,
            },
            credential,
            None,
            || {
                if load()? != prepared {
                    return Err(Error::Conflict);
                }
                Ok(())
            },
        )
    }
}
