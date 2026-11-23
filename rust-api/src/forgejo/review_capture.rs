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
impl Client {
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
fn bound(row: Object, number: u64, expected: &str) -> Result<(PullRequest, String), Error> {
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
