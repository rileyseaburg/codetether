//! Read-only PR snapshot from the configured Forgejo repository.
use super::{
    client::{Client, number, object},
    publisher::Error,
};
use crate::json::{Object, Value};
#[derive(Clone, Debug)]
pub struct PullRequest {
    pub number: u64,
    pub open: bool,
    pub head_sha: String,
    pub branch: String,
    pub title: String,
    pub body: String,
    pub url: String,
}
impl Client {
    pub fn pull_request(
        &self,
        number: u64,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<PullRequest, Error> {
        PullRequest::parse(self.pull_request_record(number, authorize)?, number)
    }
    pub(super) fn pull_request_record(
        &self,
        number: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        if number == 0 || number > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        let (repo, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        authorize()?;
        let response = self
            .http
            .get_json(&format!("{repo}/pulls/{number}"))
            .map_err(|_| Error::Unavailable)?;
        object(response).map_err(|_| Error::Unavailable)
    }
}
impl PullRequest {
    pub(super) fn parse(row: Object, expected: u64) -> Result<Self, Error> {
        let id = row
            .get("number")
            .and_then(number)
            .or_else(|| row.get("index").and_then(number))
            .ok_or(Error::Unavailable)?;
        if id != expected
            || row
                .get("number")
                .zip(row.get("index"))
                .is_some_and(|(a, b)| number(a) != number(b))
        {
            return Err(Error::Unavailable);
        }
        let state = text(&row, "state")?;
        if !matches!(state, "open" | "closed") {
            return Err(Error::Unavailable);
        }
        if row
            .get("merged")
            .is_some_and(|v| !matches!(v, Value::Bool(_)))
        {
            return Err(Error::Unavailable);
        }
        let Some(Value::Object(head)) = row.get("head") else {
            return Err(Error::Unavailable);
        };
        let sha = text(head, "sha")?;
        let branch = text(head, "ref")?;
        if !matches!(sha.len(), 40 | 64)
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            || branch.is_empty()
            || branch.len() > 1024
            || branch.chars().any(char::is_control)
        {
            return Err(Error::Unavailable);
        }
        Ok(Self {
            number: id,
            open: state == "open" && row.get("merged") != Some(&Value::Bool(true)),
            head_sha: sha.to_ascii_lowercase(),
            branch: branch.into(),
            title: text(&row, "title")?.chars().take(500).collect(),
            body: text(&row, "body")?.chars().take(12000).collect(),
            url: text(&row, "html_url")?.into(),
        })
    }
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) => Ok(s),
        Some(Value::Null) if key == "body" => Ok(""),
        _ => Err(Error::Unavailable),
    }
}
