//! Read-only verification of a remote task checkpointed by the legacy inbox.
use super::{client, legacy_inbox};
use crate::{
    github::mention::Mentions,
    http::client::LocalClient,
    json::{Object, Value},
};
use std::{net::SocketAddr, time::Duration};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Conflict,
    Unavailable,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub task: u64,
    pub status: String,
    pub idempotency_key: String,
}
#[derive(Debug)]
struct Expected {
    task: u64,
    issue: u64,
    pull: u64,
    comment: u64,
    actor: String,
    head: String,
    key: String,
}
fn text<'a>(o: &'a Object, k: &str) -> Result<&'a str, Error> {
    match o.get(k) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn number(o: &Object, k: &str) -> Result<u64, Error> {
    o.get(k)
        .and_then(client::number)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or(Error::Invalid)
}
fn object<'a>(o: &'a Object, k: &str) -> Result<&'a Object, Error> {
    match o.get(k) {
        Some(Value::Object(v)) => Ok(v),
        _ => Err(Error::Invalid),
    }
}
impl Expected {
    fn from_row(
        row: &Object,
        repository: &str,
        base: &str,
        mentions: &Mentions,
        bot: &str,
    ) -> Result<Self, Error> {
        legacy_inbox::project(row, repository, base, mentions, bot).map_err(|e| match e {
            legacy_inbox::Error::Forbidden => Error::Forbidden,
            _ => Error::Invalid,
        })?;
        let task = number(row, "native_task_id")?;
        if task == 0 {
            return Err(Error::Invalid);
        }
        let ctx = object(row, "context")?;
        if !mentions.is_fix_request(text(ctx, "body")?) {
            return Err(Error::Invalid);
        }
        let plan = object(row, "plan")?;
        let issue = number(ctx, "number")?;
        let comment = number(ctx, "comment_id")?;
        let is_pr = ctx.get("is_pr") == Some(&Value::Bool(true));
        let related = match plan.get("related_pr") {
            None | Some(Value::Null) => None,
            Some(Value::Object(v)) if v.is_empty() => None,
            Some(Value::Object(v)) => Some(v),
            _ => return Err(Error::Invalid),
        };
        // Mirror the old dispatcher's frozen branch/head selection, not live PR data.
        let (pull, branch, head) = if is_pr {
            (
                issue,
                text(plan, "branch")?.to_owned(),
                text(plan, "head_sha")?.to_owned(),
            )
        } else if let Some(related) = related {
            let pull = number(related, "number")?;
            if pull == 0 {
                return Err(Error::Invalid);
            }
            (
                pull,
                text(related, "branch")?.to_owned(),
                text(related, "head_sha")?.to_owned(),
            )
        } else {
            (
                0,
                format!("codetether/issue-{issue}"),
                text(plan, "head_sha")?.to_owned(),
            )
        };
        if branch.is_empty()
            || branch.len() > 1024
            || branch.chars().any(char::is_control)
            || (!head.is_empty()
                && (!matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit())))
        {
            return Err(Error::Invalid);
        }
        let key = format!(
            "forgejo-comment:{comment}:{}:fix",
            if head.is_empty() { &branch } else { &head }
        );
        if let Some(Value::Object(result)) = row.get("result") {
            if result.get("accepted") != Some(&Value::Bool(true))
                || number(result, "forgejo_agent_task_id")? != task
            {
                return Err(Error::Conflict);
            }
        } else if row.get("result") != Some(&Value::Null) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            task,
            issue,
            pull,
            comment,
            actor: text(ctx, "actor_login")?.into(),
            head,
            key,
        })
    }
    fn verify(self, remote: &Object) -> Result<Observation, Error> {
        let metadata = object(remote, "metadata")?;
        if number(remote, "id")? != self.task
            || number(remote, "issue_index")? != self.issue
            || number(remote, "pull_request_index")? != self.pull
            || text(remote, "operation")? != "fix"
            || text(remote, "idempotency_key")? != self.key
            || text(remote, "head_sha")? != self.head
            || number(metadata, "comment_id")? != self.comment
            || text(metadata, "source")? != "forgejo-agent"
            || text(metadata, "trigger_actor_login")? != self.actor
        {
            return Err(Error::Conflict);
        }
        let status = text(remote, "status")?;
        if !matches!(
            status,
            "pending" | "accepted" | "running" | "completed" | "failed" | "cancelled"
        ) {
            return Err(Error::Invalid);
        }
        Ok(Observation {
            task: self.task,
            status: status.into(),
            idempotency_key: self.key,
        })
    }
}

pub struct Client {
    http: LocalClient,
    repository: String,
    path: String,
}
impl Client {
    pub fn new(address: SocketAddr, repository: &str, token: &str) -> Result<Self, Error> {
        super::owner_identity::identities(repository, 1, &"0".repeat(40))
            .map_err(|_| Error::Invalid)?;
        let (owner, repo) = repository.split_once('/').ok_or(Error::Invalid)?;
        Ok(Self {
            http: LocalClient::new(address, Duration::from_secs(30))
                .map_err(|_| Error::Invalid)?
                .with_token(token)
                .map_err(|_| Error::Invalid)?,
            repository: repository.into(),
            path: format!(
                "/api/v1/repos/{}/{}/agent/tasks",
                client::segment(owner),
                client::segment(repo)
            ),
        })
    }
    /// Caller supplies an authorized persisted row and revalidates it in the callback.
    /// This observation never grants ownership or permission to restart execution.
    pub fn inspect(
        &self,
        row: &Object,
        base: &str,
        mentions: &Mentions,
        bot: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Observation, Error> {
        authorize()?;
        let expected = Expected::from_row(row, &self.repository, base, mentions, bot)?;
        authorize()?;
        let response = self
            .http
            .get_json(&format!("{}/{}", self.path, expected.task))
            .map_err(|_| Error::Unavailable)?;
        authorize()?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let remote = client::object(response).map_err(|_| Error::Invalid)?;
        expected.verify(&remote)
    }
}
#[cfg(test)]
#[path = "legacy_task_tests.rs"]
mod tests;
