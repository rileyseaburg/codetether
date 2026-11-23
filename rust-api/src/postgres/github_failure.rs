//! Report failures from authoritative native GitHub clone/build/fix admissions.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_publish::{Gateway, Message, Outcome as Publication},
    usage::Config,
};
use crate::{
    http::Request,
    json::{Object, Value},
    policy::access::IdentityVerifier,
};
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub task: String,
    pub number: u64,
    pub body: String,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Idle,
    Reported(String),
    Pending(String),
}
pub fn next(
    config: &Config,
    binding: &Binding<'_>,
    mut authorize: impl FnMut(&Object) -> Result<(), Error>,
) -> Result<Option<Failure>, Error> {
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
        include_str!("../../sql/github_failures.sql"),
        &[
            Some(binding.tenant),
            Some(&binding.installation.to_string()),
            Some(binding.repository),
            Some(binding.workspace),
        ],
    )?;
    let result = if let Some(row) = row {
        if text(&row, "worker")? != Some(binding.worker)
            || text(&row, "model")? != Some(binding.model)
        {
            return Err(Error::Conflict);
        }
        let Some(Value::Object(context)) = row.get("context") else {
            return Err(Error::Invalid);
        };
        let Some(Value::Number(number)) = context.get("issue_number") else {
            return Err(Error::Invalid);
        };
        let number = number
            .as_str()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid)?;
        let task = text(&row, "id")?.ok_or(Error::Invalid)?;
        if task.is_empty() || task.len() > 200 || task.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let status = text(&row, "status")?.ok_or(Error::Invalid)?;
        let detail = text(&row, "error")?
            .filter(|s| !s.trim().is_empty())
            .or(text(&row, "result")?.filter(|s| !s.trim().is_empty()))
            .unwrap_or("");
        let mut end = detail.len().min(50_000);
        while !detail.is_char_boundary(end) {
            end -= 1
        }
        let suffix = if end < detail.len() {
            "\n\n[Output truncated]"
        } else {
            ""
        };
        let body = format!(
            "## CodeTether\n\nTask `{task}` ended with status `{status}`.\n\n{}{suffix}",
            &detail[..end]
        );
        Some(Failure {
            task: task.into(),
            number,
            body,
        })
    } else {
        None
    };
    authorize(&workspace)?;
    command(&mut c, "COMMIT", Transaction::Idle).map_err(|_| Error::OutcomeUnknown)?;
    Ok(result)
}
impl<A: Authenticate> Runtime<A> {
    /// Service-level step; repository and workspace come from trusted config.
    pub fn report_github_failure(
        &self,
        binding: &Binding<'_>,
        gateway: &Gateway<'_>,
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
        let Some(failure) = next(&self.database, binding, |w| {
            self.authorize_github_workspace(binding, credential, subject, w)
        })?
        else {
            return Ok(Outcome::Idle);
        };
        let operation = format!("terminal:{}", failure.task);
        let publication = self.publish_github_comment(
            binding,
            gateway,
            &Message {
                operation: &operation,
                number: failure.number,
                body: &failure.body,
            },
            credential,
        )?;
        match publication {
            Publication::Sent(_) => Ok(Outcome::Reported(failure.task)),
            Publication::Existing(state) if state == "sent" => Ok(Outcome::Reported(failure.task)),
            Publication::Existing(state) => Ok(Outcome::Pending(state)),
            Publication::Rejected(status) => Ok(Outcome::Pending(format!("rejected:{status}"))),
        }
    }
}
