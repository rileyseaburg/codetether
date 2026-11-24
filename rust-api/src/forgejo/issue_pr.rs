//! Prepare a PR from remote evidence. The caller must persist the prepared
//! intent and serialize publication before invoking the single-attempt write.
use super::{
    client::{Client, number, object, segment},
    publisher::Error,
    pull_request::PullRequest,
};
use crate::json::{self, Object, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub issue: u64,
    pub branch: String,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
fn child<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
impl Client {
    fn pr_root(&self) -> Result<&str, Error> {
        self.path
            .rsplit_once("/agent/tasks/")
            .map(|(r, _)| r)
            .ok_or(Error::Invalid)
    }
    fn pr_read(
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
        object(response).map_err(|_| Error::Unavailable)
    }
    fn issue_branch_head(
        &self,
        branch: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<String, Error> {
        let row = self.pr_read(
            &format!("{}/branches/{}", self.pr_root()?, segment(branch)),
            authorize,
        )?;
        let head = text(child(&row, "commit")?, "id")?;
        if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Unavailable);
        }
        Ok(head.to_ascii_lowercase())
    }
    fn issue_pr_binding(
        &self,
        issue: u64,
        branch: &str,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        if issue == 0 || issue > i64::MAX as u64 || branch != format!("codetether/issue-{issue}") {
            return Err(Error::Invalid);
        }
        let row = self.pr_read(
            &format!("{}/agent/tasks/{}", self.pr_root()?, self.task),
            authorize,
        )?;
        if row.get("id").and_then(number) != Some(self.task)
            || row.get("issue_index").and_then(number) != Some(issue)
            || text(&row, "branch")? != branch
            || text(&row, "operation")? != "fix"
            || !matches!(text(&row, "status")?, "pending" | "running" | "queued")
        {
            return Err(Error::Invalid);
        }
        Ok(row)
    }
    fn open_source_issue(
        &self,
        issue: u64,
        authorize: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        let row = self.pr_read(&format!("{}/issues/{issue}", self.pr_root()?), authorize)?;
        if row.get("number").and_then(number) != Some(issue)
            || text(&row, "state")? != "open"
            || row.get("pull_request").is_some_and(|v| v != &Value::Null)
        {
            return Err(Error::Invalid);
        }
        Ok(row)
    }
    /// Read-only preparation after existing-PR discovery has returned no match.
    /// The comparison must contain the exact remote head and a nonempty diff.
    pub fn prepare_issue_pr(
        &self,
        issue: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Prepared, Error> {
        let branch = format!("codetether/issue-{issue}");
        let native = self.issue_pr_binding(issue, &branch, &mut authorize)?;
        let head = self.issue_branch_head(&branch, &mut authorize)?;
        let source = self.open_source_issue(issue, &mut authorize)?;
        let repository = self.pr_read(self.pr_root()?, &mut authorize)?;
        if text(&repository, "full_name")? != self.repository()
            || repository.get("has_pull_requests") != Some(&Value::Bool(true))
        {
            return Err(Error::Invalid);
        }
        let base = text(&repository, "default_branch")?;
        crate::github::checkout::branch(base).map_err(|_| Error::Invalid)?;
        let comparison = self.pr_read(
            &format!(
                "{}/compare/{}...{}",
                self.pr_root()?,
                segment(base),
                segment(&branch)
            ),
            &mut authorize,
        )?;
        let Some(Value::Array(files)) = comparison.get("files") else {
            return Err(Error::Unavailable);
        };
        let Some(Value::Array(commits)) = comparison.get("commits") else {
            return Err(Error::Unavailable);
        };
        if files.is_empty() || !commits.iter().any(|v|matches!(v,Value::Object(c) if text(c,"sha").is_ok_and(|s|s.eq_ignore_ascii_case(&head)))) {return Err(Error::Invalid);}
        if self.issue_branch_head(&branch, &mut authorize)? != head {
            return Err(Error::Invalid);
        }
        let title = format!(
            "Fix #{issue}: {}",
            text(&source, "title")?
                .chars()
                .take(150)
                .collect::<String>()
        );
        let url = text(&native, "html_url")?;
        if !url.starts_with("https://")
            || url.chars().any(char::is_control)
            || url.contains([')', '('])
        {
            return Err(Error::Invalid);
        }
        let count = files.len();
        let body = format!(
            "## Summary\n\nChanges on `{branch}` for issue #{issue}.\n\n- Remote head: `{head}`\n- Target branch: `{base}`\n- Changed files in the remote comparison: {count}\n\n## Validation\n\n**Static/local:** the publisher inspected the remote branch and its non-empty comparison against the target branch.\n\n**Not-run by the publisher:** compilation, tests, and post-change runtime verification. This PR does not assert that CI is green.\n\n[Worker outcome and validation limitations]({url})\n\nRefs #{issue}.\n\n<!-- codetether-issue-pr:{issue} -->"
        );
        Ok(Prepared {
            issue,
            branch,
            head,
            base: base.into(),
            title,
            body,
        })
    }
    /// One POST, never a retry. A durable owner must reconcile uncertain outcomes
    /// by branch before deciding whether a prepared intent has been delivered.
    pub fn create_issue_pr(
        &self,
        prepared: &Prepared,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<PullRequest, Error> {
        self.issue_pr_binding(prepared.issue, &prepared.branch, &mut authorize)?;
        self.open_source_issue(prepared.issue, &mut authorize)?;
        if self.issue_branch_head(&prepared.branch, &mut authorize)? != prepared.head {
            return Err(Error::Invalid);
        }
        let payload = Value::Object(Object::from([
            ("head".into(), Value::String(prepared.branch.clone())),
            ("base".into(), Value::String(prepared.base.clone())),
            ("title".into(), Value::String(prepared.title.clone())),
            ("body".into(), Value::String(prepared.body.clone())),
        ]));
        authorize()?;
        let response = self
            .http
            .post_json(
                &format!("{}/pulls", self.pr_root()?),
                json::encode(&payload).as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        if !matches!(response.status, 200 | 201) {
            return Err(Error::OutcomeUnknown);
        }
        let row = object(response).map_err(|_| Error::OutcomeUnknown)?;
        let validate = || -> Result<PullRequest, Error> {
            let id = row
                .get("number")
                .and_then(number)
                .filter(|v| *v > 0 && *v <= i64::MAX as u64)
                .ok_or(Error::Invalid)?;
            let head = child(&row, "head")?;
            if text(child(head, "repo")?, "full_name")? != self.repository()
                || text(child(&row, "base")?, "ref")? != prepared.base
            {
                return Err(Error::Invalid);
            }
            let pr = PullRequest::parse(row.clone(), id)?;
            if !pr.open || pr.branch != prepared.branch || pr.head_sha != prepared.head {
                return Err(Error::Invalid);
            }
            Ok(pr)
        };
        validate().map_err(|_| Error::OutcomeUnknown)
    }
}

impl Prepared {
    pub(crate) fn record(&self) -> Object {
        let mut row = Object::from([("issue".into(), self.issue.into())]);
        for (key, value) in [
            ("branch", &self.branch),
            ("head", &self.head),
            ("base", &self.base),
            ("title", &self.title),
            ("body", &self.body),
        ] {
            row.insert(key.into(), Value::String(value.clone()));
        }
        row
    }
    pub(crate) fn from_record(row: &Object) -> Result<Self, Error> {
        let issue = row
            .get("issue")
            .and_then(number)
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
            .ok_or(Error::Invalid)?;
        Ok(Self {
            issue,
            branch: text(row, "branch")?.into(),
            head: text(row, "head")?.into(),
            base: text(row, "base")?.into(),
            title: text(row, "title")?.into(),
            body: text(row, "body")?.into(),
        })
    }
}

impl Client {
    /// Reconcile a visible PR against the complete persisted publication target.
    pub fn confirm_issue_pr(
        &self,
        id: u64,
        prepared: &Prepared,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<PullRequest, Error> {
        let row = self.pull_request_record(id, authorize)?;
        let head = child(&row, "head")?;
        if text(child(head, "repo")?, "full_name")? != self.repository()
            || text(child(&row, "base")?, "ref")? != prepared.base
        {
            return Err(Error::Invalid);
        }
        let pr = PullRequest::parse(row, id)?;
        if !pr.open || pr.branch != prepared.branch || pr.head_sha != prepared.head {
            return Err(Error::Invalid);
        }
        Ok(pr)
    }
}
