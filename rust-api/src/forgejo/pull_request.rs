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

impl Client {
    /// Resolve an issue's work branch before review admission. Scan to an empty
    /// page (servers may cap page size), then refresh the selected PR. Multiple
    /// matching PRs or an incomplete/unstable scan require reconciliation.
    pub fn find_open_pull_request(
        &self,
        branch: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<PullRequest>, Error> {
        if branch.is_empty() || branch.len() > 1024 || branch.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let (root, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        let mut seen = std::collections::BTreeSet::new();
        let mut found = None;
        let started = std::time::Instant::now();
        for page in 1..=100 {
            if started.elapsed() >= std::time::Duration::from_secs(30) {
                return Err(Error::Unavailable);
            }
            authorize()?;
            let response = self
                .http
                .get_json(&format!("{root}/pulls?state=open&limit=50&page={page}"))
                .map_err(|_| Error::Unavailable)?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let Value::Array(rows) = crate::json::parse(
                std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?,
            )
            .map_err(|_| Error::Unavailable)?
            else {
                return Err(Error::Unavailable);
            };
            if rows.is_empty() {
                let Some(number) = found else {
                    return Ok(None);
                };
                if started.elapsed() >= std::time::Duration::from_secs(30) {
                    return Err(Error::Unavailable);
                }
                let row = self.pull_request_record(number, &mut authorize)?;
                if !same_branch(&row, self.repository(), branch)? {
                    return Err(Error::Unavailable);
                }
                let pr = PullRequest::parse(row, number)?;
                if !pr.open {
                    return Err(Error::Unavailable);
                }
                return Ok(Some(pr));
            }
            if rows.len() > 50 {
                return Err(Error::Unavailable);
            }
            for value in rows {
                let Value::Object(row) = value else {
                    return Err(Error::Unavailable);
                };
                let id = row
                    .get("number")
                    .and_then(number)
                    .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                    .ok_or(Error::Unavailable)?;
                if !seen.insert(id) {
                    return Err(Error::Unavailable);
                }
                if same_branch(&row, self.repository(), branch)? && found.replace(id).is_some() {
                    return Err(Error::Unavailable);
                }
            }
        }
        Err(Error::Unavailable)
    }
}
fn same_branch(row: &Object, repository: &str, branch: &str) -> Result<bool, Error> {
    let Some(Value::Object(head)) = row.get("head") else {
        return Err(Error::Unavailable);
    };
    if text(head, "ref")? != branch {
        return Ok(false);
    }
    let Some(Value::Object(repo)) = head.get("repo") else {
        return Err(Error::Unavailable);
    };
    Ok(text(repo, "full_name")? == repository)
}

impl PullRequest {
    pub(crate) fn snapshot(&self) -> Object {
        Object::from([
            ("number".into(), self.number.into()),
            (
                "state".into(),
                Value::String(if self.open { "open" } else { "closed" }.into()),
            ),
            (
                "head".into(),
                Value::Object(Object::from([
                    ("sha".into(), Value::String(self.head_sha.clone())),
                    ("ref".into(), Value::String(self.branch.clone())),
                ])),
            ),
            ("title".into(), Value::String(self.title.clone())),
            ("body".into(), Value::String(self.body.clone())),
            ("html_url".into(), Value::String(self.url.clone())),
        ])
    }
    pub(crate) fn from_snapshot(row: Object) -> Result<Self, Error> {
        let id = row
            .get("number")
            .and_then(number)
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid)?;
        Self::parse(row, id)
    }
}
impl Client {
    pub fn bound_pull_request(
        &self,
        number: u64,
        branch: &str,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<PullRequest, Error> {
        if branch.is_empty() || branch.len() > 1024 || branch.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let row = self.pull_request_record(number, authorize)?;
        if !same_branch(&row, self.repository(), branch)? {
            return Err(Error::Unavailable);
        }
        let pr = PullRequest::parse(row, number)?;
        if !pr.open {
            return Err(Error::Unavailable);
        }
        Ok(pr)
    }
}
