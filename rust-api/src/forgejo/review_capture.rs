//! Capture a complete diff only while its reviewable PR head stays unchanged.
use super::{
    client::Client,
    publisher::Error,
    pull_request::PullRequest,
    review_evidence::{self, Chunk},
};
use crate::json::{Object, Value};
pub struct Capture {
    pub pull_request: PullRequest,
    pub base_sha: String,
    pub diff_sha256: String,
    pub diff_bytes: usize,
    pub chunks: Vec<Chunk>,
}
pub struct Evidence {
    pub capture: Capture,
    pub checks: Vec<Object>,
}
impl Evidence {
    /// Repository comes from trusted integration configuration.
    pub fn context(&self, repository: &str) -> Object {
        let c = &self.capture;
        Object::from([
            ("repo".into(), Value::String(repository.into())),
            ("pr".into(), c.pull_request.number.into()),
            (
                "head".into(),
                Value::String(c.pull_request.head_sha.clone()),
            ),
            ("base_sha".into(), Value::String(c.base_sha.clone())),
            ("title".into(), Value::String(c.pull_request.title.clone())),
            (
                "description".into(),
                Value::String(c.pull_request.body.chars().take(4000).collect()),
            ),
            (
                "ci".into(),
                Value::Array(self.checks.iter().cloned().map(Value::Object).collect()),
            ),
            (
                "complete_diff_sha256".into(),
                Value::String(c.diff_sha256.clone()),
            ),
            ("complete_diff_bytes".into(), (c.diff_bytes as u64).into()),
        ])
    }
}
impl Client {
    pub fn bound_review_head(
        &self,
        number: u64,
        expected: &str,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(PullRequest, String), Error> {
        bound(
            self.pull_request_record(number, authorize)?,
            number,
            expected,
        )
    }
    pub fn capture_review_evidence(
        &self,
        number: u64,
        expected: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Evidence, Error> {
        let capture = self.capture_review_diff(number, expected, &mut authorize)?;
        let checks = self.review_checks(expected, &mut authorize)?;
        let (_, base) = bound(
            self.pull_request_record(number, &mut authorize)?,
            number,
            expected,
        )?;
        if base != capture.base_sha {
            return Err(Error::Unavailable);
        }
        Ok(Evidence { capture, checks })
    }
    /// The callback must check current permissions and operator pause state
    /// before every request. No partial capture is returned on head movement.
    pub fn capture_review_diff(
        &self,
        number: u64,
        expected: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Capture, Error> {
        if !matches!(expected.len(), 40 | 64) || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid);
        }
        let (pr, base) = bound(
            self.pull_request_record(number, &mut authorize)?,
            number,
            expected,
        )?;
        let (repo, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        authorize()?;
        let response = self
            .http
            .get_bytes(
                &format!("{repo}/pulls/{number}.diff"),
                review_evidence::MAX_DIFF,
            )
            .map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let (_, after_base) = bound(
            self.pull_request_record(number, &mut authorize)?,
            number,
            expected,
        )?;
        if after_base != base {
            return Err(Error::Unavailable);
        }
        let chunks = review_evidence::split_diff(&response.body).map_err(|_| Error::Unavailable)?;
        Ok(Capture {
            pull_request: pr,
            base_sha: base,
            diff_sha256: review_evidence::digest(&response.body),
            diff_bytes: response.body.len(),
            chunks,
        })
    }
}
pub(super) fn bound(row: Object, number: u64, expected: &str) -> Result<(PullRequest, String), Error> {
    for key in ["draft", "work_in_progress"] {
        if !matches!(row.get(key), None | Some(Value::Bool(false))) {
            return Err(Error::Unavailable);
        }
    }
    let Some(Value::Object(base)) = row.get("base") else {
        return Err(Error::Unavailable);
    };
    let Some(Value::String(sha)) = base.get("sha") else {
        return Err(Error::Unavailable);
    };
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Unavailable);
    }
    let base = sha.to_ascii_lowercase();
    let pr = PullRequest::parse(row, number)?;
    let title = pr.title.to_lowercase();
    if !pr.open
        || !pr.head_sha.eq_ignore_ascii_case(expected)
        || ["wip:", "[wip]", "draft:"]
            .iter()
            .any(|p| title.starts_with(p))
    {
        return Err(Error::Unavailable);
    }
    Ok((pr, base))
}
