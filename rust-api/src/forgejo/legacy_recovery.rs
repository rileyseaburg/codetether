//! Read-only recovery of legacy delivery intent from an authenticated Forgejo.
//! Eligibility is a snapshot, not permission to enqueue or execute work.
use super::issue_event::{self, Event};
use crate::{
    github::mention::Mentions,
    http::client::LocalClient,
    json::{self, Object, Value},
};
use std::{net::SocketAddr, time::Duration};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Delivery {
    repository: String,
    issue: u64,
    comment: Option<u64>,
    event: &'static str,
}
impl Delivery {
    /// Cross-check a stored legacy row against its canonical logical key.
    pub fn from_record(
        repository: &str,
        issue: u64,
        event: &str,
        key: &str,
    ) -> Result<Self, Error> {
        super::owner_identity::identities(repository, issue, &"0".repeat(40))
            .map_err(|_| Error::Invalid)?;
        let tail = key
            .strip_prefix(&format!("{repository}#{issue}:"))
            .ok_or(Error::Invalid)?;
        let (comment, event) = match event {
            "issues" | "issue" if tail == format!("{event}:body") => (None, "issues"),
            "issue_comment" | "pull_request_comment" => {
                let text = tail.strip_prefix("comment:").ok_or(Error::Invalid)?;
                let id = text.parse::<u64>().map_err(|_| Error::Invalid)?;
                if id == 0 || id > i64::MAX as u64 || id.to_string() != text {
                    return Err(Error::Invalid);
                }
                (Some(id), "issue_comment")
            }
            _ => return Err(Error::Invalid),
        };
        Ok(Self {
            repository: repository.into(),
            issue,
            comment,
            event,
        })
    }
}
pub enum Outcome {
    Eligible(Event),
    Ineligible(&'static str),
}
pub struct Client {
    http: LocalClient,
    repository: String,
    root: String,
}
impl Client {
    /// The gateway and repository come from operator configuration, never legacy URLs.
    pub fn new(address: SocketAddr, repository: &str, token: &str) -> Result<Self, Error> {
        super::owner_identity::identities(repository, 1, &"0".repeat(40))
            .map_err(|_| Error::Invalid)?;
        let (owner, name) = repository.split_once('/').ok_or(Error::Invalid)?;
        Ok(Self {
            http: LocalClient::new(address, Duration::from_secs(30))
                .map_err(|_| Error::Invalid)?
                .with_token(token)
                .map_err(|_| Error::Invalid)?,
            repository: repository.into(),
            root: format!(
                "/api/v1/repos/{}/{}",
                super::client::segment(owner),
                super::client::segment(name)
            ),
        })
    }
    fn get(
        &self,
        path: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        authorize()?;
        let response = self.http.get_json(path).map_err(|_| Error::Unavailable)?;
        authorize()?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        super::client::object(response).map_err(|_| Error::Invalid)
    }
    /// Does not create receipts, tasks, provider comments or database mutations.
    /// The caller must check local work and revalidate admission independently.
    pub fn inspect(
        &self,
        delivery: &Delivery,
        mentions: &Mentions,
        bot: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Outcome, Error> {
        if delivery.repository != self.repository {
            return Err(Error::Forbidden);
        }
        let tasks = self.get(
            &format!(
                "{}/agent/tasks?issue_index={}&limit=1",
                self.root, delivery.issue
            ),
            &mut authorize,
        )?;
        let Some(Value::Array(rows)) = tasks.get("tasks") else {
            return Err(Error::Invalid);
        };
        let total = match tasks.get("total_count") {
            None => 0,
            Some(value) => super::client::number(value).ok_or(Error::Invalid)?,
        };
        if !rows.is_empty() || total > 0 {
            return Ok(Outcome::Ineligible("existing-native-work"));
        }
        let issue_path = format!("{}/issues/{}", self.root, delivery.issue);
        let issue = self.get(&issue_path, &mut authorize)?;
        check_number(&issue, delivery.issue)?;
        match text(&issue, "state")? {
            "closed" => return Ok(Outcome::Ineligible("issue-not-open")),
            "open" => (),
            _ => return Err(Error::Invalid),
        }
        let repository = self.get(&self.root, &mut authorize)?;
        if text(&repository, "full_name")? != self.repository {
            return Err(Error::Forbidden);
        }
        let mut payload = Object::from([
            ("issue".into(), Value::Object(issue)),
            ("repository".into(), Value::Object(repository)),
            ("action".into(), Value::String("opened".into())),
        ]);
        if let Some(id) = delivery.comment {
            let comment = self.get(
                &format!("{}/issues/comments/{id}", self.root),
                &mut authorize,
            )?;
            if comment.get("id").and_then(super::client::number) != Some(id) {
                return Err(Error::Invalid);
            }
            // Bind to the full repository/issue path, not just the trailing number.
            let url = text(&comment, "issue_url")?;
            let rest = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .ok_or(Error::Invalid)?;
            let (authority, path) = rest.split_once('/').ok_or(Error::Invalid)?;
            if authority.is_empty() || format!("/{path}") != issue_path {
                return Ok(Outcome::Ineligible("comment-issue-mismatch"));
            }
            payload.insert("comment".into(), Value::Object(comment));
            payload.insert("action".into(), Value::String("created".into()));
        }
        let raw = json::encode(&Value::Object(payload));
        let event = issue_event::from_payload(delivery.event, raw.as_bytes(), mentions, bot)
            .map_err(|_| Error::Invalid)?;
        let Some(event) = event else {
            return Ok(Outcome::Ineligible("no-current-actionable-mention"));
        };
        if event.repository() != self.repository || event.issue_number() != delivery.issue {
            return Err(Error::Forbidden);
        }
        if event.context().get("actionable") != Some(&Value::Bool(true)) {
            return Ok(Outcome::Ineligible("no-current-actionable-mention"));
        }
        authorize()?;
        Ok(Outcome::Eligible(event))
    }
}
fn text<'a>(object: &'a Object, name: &str) -> Result<&'a str, Error> {
    match object.get(name) {
        Some(Value::String(value)) => Ok(value),
        _ => Err(Error::Invalid),
    }
}
fn check_number(object: &Object, expected: u64) -> Result<(), Error> {
    let number = object
        .get("number")
        .or_else(|| object.get("index"))
        .and_then(super::client::number);
    if number != Some(expected)
        || object
            .get("number")
            .zip(object.get("index"))
            .is_some_and(|(a, b)| a != b)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
#[cfg(test)]
#[path = "legacy_recovery_tests.rs"]
mod tests;
