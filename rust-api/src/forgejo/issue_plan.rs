//! Resolve issue requirements and a pinned checkout through configured Forgejo.
use crate::{
    http::client::LocalClient,
    json::{Object, Value},
};
use std::{net::SocketAddr, time::Duration};
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Forbidden,
    Unavailable,
    Closed,
    Fork,
    HeadAdvanced,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub repository: String,
    pub number: u64,
    pub pull_request: u64,
    pub related_issue: Option<u64>,
    pub title: String,
    pub description: String,
    pub clone_url: String,
    pub base_branch: String,
    pub checkout_branch: String,
    pub work_branch: String,
    pub head_sha: String,
}
pub struct Client {
    http: LocalClient,
    root: String,
    repository: String,
    clone_url: String,
}
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn child<'a>(o: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match o.get(key) {
        Some(Value::Object(s)) => Ok(s),
        _ => Err(Error::Invalid),
    }
}
fn number(o: &Object, expected: u64) -> Result<(), Error> {
    let read = |v: &Value| super::client::number(v);
    let actual = o.get("number").or_else(|| o.get("index")).and_then(read);
    if actual != Some(expected)
        || o.get("number")
            .zip(o.get("index"))
            .is_some_and(|(a, b)| read(a) != read(b))
    {
        Err(Error::Invalid)
    } else {
        Ok(())
    }
}
fn branch(s: &str) -> Result<String, Error> {
    crate::github::checkout::branch(s).map_err(|_| Error::Invalid)
}
fn sha(s: &str) -> Result<String, Error> {
    if !matches!(s.len(), 40 | 64) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Err(Error::Invalid)
    } else {
        Ok(s.to_ascii_lowercase())
    }
}
fn opened(o: &Object) -> Result<(), Error> {
    match text(o, "state")? {
        "open" => Ok(()),
        "closed" => Err(Error::Closed),
        _ => Err(Error::Invalid),
    }
}
impl Client {
    /// `clone_url` is the operator-authorized HTTPS repository, not webhook data.
    pub fn new(
        address: SocketAddr,
        repository: &str,
        clone_url: &str,
        token: &str,
    ) -> Result<Self, Error> {
        super::owner_identity::identities(repository, 1, &"0".repeat(40))
            .map_err(|_| Error::Invalid)?;
        crate::git_remote::Remote::parse(clone_url).map_err(|_| Error::Invalid)?;
        let (_, path) = clone_url
            .strip_prefix("https://")
            .and_then(|s| s.split_once('/'))
            .ok_or(Error::Invalid)?;
        if path != format!("{repository}.git") {
            return Err(Error::Invalid);
        }
        let (owner, repo) = repository.split_once('/').ok_or(Error::Invalid)?;
        Ok(Self {
            http: LocalClient::new(address, Duration::from_secs(30))
                .map_err(|_| Error::Invalid)?
                .with_token(token)
                .map_err(|_| Error::Invalid)?,
            root: format!(
                "/api/v1/repos/{}/{}",
                super::client::segment(owner),
                super::client::segment(repo)
            ),
            repository: repository.into(),
            clone_url: clone_url.into(),
        })
    }
    fn fetch(
        &self,
        path: &str,
        optional: bool,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<Object>, Error> {
        authorize()?;
        let response = self.http.get_json(path).map_err(|_| Error::Unavailable)?;
        authorize()?;
        if optional && response.status == 404 {
            return Ok(None);
        }
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        super::client::object(response)
            .map(Some)
            .map_err(|_| Error::Unavailable)
    }
    /// Read-only. Persist the resulting plan before any task-creation mutation.
    /// Related automation PRs are resolved before choosing a new issue branch.
    pub fn resolve(
        &self,
        id: u64,
        is_pr: bool,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Plan, Error> {
        self.resolve_with_reuse(id, is_pr, true, authorize)
    }
    pub fn resolve_with_reuse(
        &self,
        id: u64,
        is_pr: bool,
        reuse_related: bool,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Plan, Error> {
        if id == 0 || id > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        let repo = self
            .fetch(&self.root, false, &mut authorize)?
            .ok_or(Error::Unavailable)?;
        if text(&repo, "full_name")? != self.repository
            || text(&repo, "clone_url")? != self.clone_url
        {
            return Err(Error::Forbidden);
        }
        let default = branch(text(&repo, "default_branch")?)?;
        let issue = self
            .fetch(&format!("{}/issues/{id}", self.root), false, &mut authorize)?
            .ok_or(Error::Unavailable)?;
        number(&issue, id)?;
        opened(&issue)?;
        let title = text(&issue, "title")?;
        let description = match issue.get("body") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s,
            _ => return Err(Error::Invalid),
        };
        if title.is_empty()
            || title.len() > 4096
            || title.contains('\0')
            || description.len() > 256 * 1024
            || description.contains('\0')
        {
            return Err(Error::Invalid);
        }
        if !is_pr
            && issue
                .get("pull_request")
                .is_some_and(|v| !matches!(v, Value::Null))
        {
            return Err(Error::Invalid);
        }
        let related = if !is_pr && reuse_related {
            let client = super::related_pr::Client {
                http: self.http.clone(),
                root: format!("{}/pulls", self.root),
            };
            let mut denied = None;
            let result = client.find(id, title, || {
                authorize().map_err(|error| {
                    denied = Some(error);
                    super::related_pr::Error::Forbidden
                })
            });
            if let Some(error) = denied {
                return Err(error);
            }
            result.map_err(|error| match error {
                super::related_pr::Error::Invalid => Error::Invalid,
                super::related_pr::Error::Forbidden => Error::Forbidden,
                _ => Error::Unavailable,
            })?
        } else {
            None
        };
        let pr_number = if is_pr {
            id
        } else {
            related.as_ref().map_or(0, |r| r.number)
        };
        let (base_branch, checkout_branch, work_branch, head_sha) = if pr_number > 0 {
            let pr = self
                .fetch(
                    &format!("{}/pulls/{pr_number}", self.root),
                    false,
                    &mut authorize,
                )?
                .ok_or(Error::Unavailable)?;
            number(&pr, pr_number)?;
            opened(&pr)?;
            if pr.get("merged") != Some(&Value::Bool(false)) {
                return Err(Error::Closed);
            }
            let head = child(&pr, "head")?;
            let base = child(&pr, "base")?;
            if text(child(base, "repo")?, "full_name")? != self.repository {
                return Err(Error::Forbidden);
            }
            if text(child(head, "repo")?, "full_name")? != self.repository {
                return Err(Error::Fork);
            }
            if related.is_some() && !super::related_pr::same_family(title, text(&pr, "title")?) {
                return Err(Error::Invalid);
            }
            let work = branch(text(head, "ref")?)?;
            if related.as_ref().is_some_and(|candidate| {
                candidate.branch != work
                    || !candidate
                        .head_sha
                        .eq_ignore_ascii_case(text(head, "sha").unwrap_or(""))
            }) {
                return Err(Error::HeadAdvanced);
            }
            (
                branch(text(base, "ref")?)?,
                work.clone(),
                work,
                sha(text(head, "sha")?)?,
            )
        } else {
            if issue
                .get("pull_request")
                .is_some_and(|v| !matches!(v, Value::Null))
            {
                return Err(Error::Invalid);
            }
            let work = format!("codetether/issue-{id}");
            let existing = self.fetch(
                &format!("{}/branches/{}", self.root, super::client::segment(&work)),
                true,
                &mut authorize,
            )?;
            let (source, record) = if let Some(record) = existing {
                (work.clone(), record)
            } else {
                let record = self
                    .fetch(
                        &format!(
                            "{}/branches/{}",
                            self.root,
                            super::client::segment(&default)
                        ),
                        false,
                        &mut authorize,
                    )?
                    .ok_or(Error::Unavailable)?;
                (default.clone(), record)
            };
            if text(&record, "name")? != source {
                return Err(Error::Invalid);
            }
            let commit = sha(text(child(&record, "commit")?, "id")?)?;
            (default, source, work, commit)
        };
        Ok(Plan {
            repository: self.repository.clone(),
            number: id,
            pull_request: pr_number,
            related_issue: related.map(|r| r.issue),
            title: title.into(),
            description: description.into(),
            clone_url: self.clone_url.clone(),
            base_branch,
            checkout_branch,
            work_branch,
            head_sha,
        })
    }
}

impl Plan {
    pub(crate) fn object(&self) -> Object {
        let mut out = Object::new();
        for (key, value) in [
            ("repository", &self.repository),
            ("title", &self.title),
            ("description", &self.description),
            ("clone_url", &self.clone_url),
            ("base_branch", &self.base_branch),
            ("checkout_branch", &self.checkout_branch),
            ("work_branch", &self.work_branch),
            ("head_sha", &self.head_sha),
        ] {
            out.insert(key.into(), Value::String(value.clone()));
        }
        out.insert("number".into(), self.number.into());
        out.insert("pull_request".into(), self.pull_request.into());
        if let Some(issue) = self.related_issue {
            out.insert("related_issue".into(), issue.into());
        }
        out
    }
    pub(crate) fn from_object(o: &Object) -> Result<Self, Error> {
        let number = o
            .get("number")
            .and_then(super::client::number)
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid)?;
        let pull_request = o
            .get("pull_request")
            .and_then(super::client::number)
            .ok_or(Error::Invalid)?;
        let related_issue = match o.get("related_issue") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                super::client::number(value)
                    .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                    .ok_or(Error::Invalid)?,
            ),
        };
        if pull_request > i64::MAX as u64
            || (related_issue.is_none() && pull_request != 0 && pull_request != number)
            || (related_issue.is_some() && pull_request == 0)
        {
            return Err(Error::Invalid);
        }
        if let Some(issue) = related_issue {
            let expected = format!("codetether/issue-{issue}");
            if text(o, "work_branch")? != expected || text(o, "checkout_branch")? != expected {
                return Err(Error::Invalid);
            }
        }
        let repository = text(o, "repository")?;
        let clone_url = text(o, "clone_url")?;
        Client::new(
            "127.0.0.1:1".parse().map_err(|_| Error::Invalid)?,
            repository,
            clone_url,
            "validation-only",
        )?;
        let title = text(o, "title")?;
        let description = text(o, "description")?;
        if title.is_empty()
            || title.len() > 4096
            || title.contains('\0')
            || description.len() > 256 * 1024
            || description.contains('\0')
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            repository: repository.into(),
            number,
            pull_request,
            related_issue,
            title: title.into(),
            description: description.into(),
            clone_url: clone_url.into(),
            base_branch: branch(text(o, "base_branch")?)?,
            checkout_branch: branch(text(o, "checkout_branch")?)?,
            work_branch: branch(text(o, "work_branch")?)?,
            head_sha: sha(text(o, "head_sha")?)?,
        })
    }
}
