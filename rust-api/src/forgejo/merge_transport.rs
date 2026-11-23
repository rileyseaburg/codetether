//! Head-pinned merge submission and read-back. The runtime must persist intent
//! and serialize/revalidate authorization and eligibility before calling submit.
use super::{
    client::{Client, number},
    publisher::Error,
};
use crate::json::{self, Object, Value};
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub head: String,
    pub merge_commit: String,
    pub url: String,
}
#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Open,
    Closed,
    Merged(Receipt),
}
fn sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}
fn text<'a>(row: &'a Object, key: &str) -> Result<&'a str, Error> {
    match row.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
fn object<'a>(row: &'a Object, key: &str) -> Result<&'a Object, Error> {
    match row.get(key) {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Error::Unavailable),
    }
}
fn valid(number: u64, head: &str) -> Result<(), Error> {
    if number == 0 || number > i64::MAX as u64 || !sha(head) {
        Err(Error::Invalid)
    } else {
        Ok(())
    }
}
impl Client {
    /// A missing merge is not proof that an earlier uncertain POST is safe to
    /// repeat. This observation never submits or retries a write.
    pub fn observe_merge_result(
        &self,
        pr_number: u64,
        head: &str,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<State, Error> {
        valid(pr_number, head)?;
        let pr = self.pull_request_record(pr_number, authorize)?;
        if pr.get("number").and_then(number) != Some(pr_number) {
            return Err(Error::Unavailable);
        }
        let actual = object(&pr, "head")?;
        if !text(actual, "sha")?.eq_ignore_ascii_case(head)
            || text(object(actual, "repo")?, "full_name")? != self.repository()
        {
            return Err(Error::Unavailable);
        }
        match (text(&pr, "state")?, pr.get("merged")) {
            ("open", Some(Value::Bool(false))) => Ok(State::Open),
            ("closed", Some(Value::Bool(false))) => Ok(State::Closed),
            ("closed", Some(Value::Bool(true))) => {
                let commit = text(&pr, "merge_commit_sha")?;
                if !sha(commit) {
                    return Err(Error::Unavailable);
                }
                let url = text(&pr, "html_url")?;
                if url.is_empty() || url.len() > 8192 || url.chars().any(char::is_control) {
                    return Err(Error::Unavailable);
                }
                Ok(State::Merged(Receipt {
                    head: head.to_ascii_lowercase(),
                    merge_commit: commit.to_ascii_lowercase(),
                    url: url.into(),
                }))
            }
            _ => Err(Error::Unavailable),
        }
    }
    /// Caller must hold a durable merge intent before entering. Exactly one
    /// POST is attempted. Any failure after submission remains outcome-unknown
    /// until reconciliation proves the exact requested head was merged.
    pub fn submit_merge(
        &self,
        pr_number: u64,
        head: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        valid(pr_number, head)?;
        let (root, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        let body = json::encode(&Value::Object(Object::from([
            ("Do".into(), Value::String("merge".into())),
            ("head_commit_id".into(), Value::String(head.into())),
            ("force_merge".into(), Value::Bool(false)),
            ("merge_when_checks_succeed".into(), Value::Bool(false)),
            ("delete_branch_after_merge".into(), Value::Bool(false)),
        ])));
        authorize()?;
        let response = self
            .http
            .post_json(&format!("{root}/pulls/{pr_number}/merge"), body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 200 {
            return Err(Error::OutcomeUnknown);
        }
        match self
            .observe_merge_result(pr_number, head, &mut authorize)
            .map_err(|_| Error::OutcomeUnknown)?
        {
            State::Merged(receipt) => Ok(receipt),
            State::Open | State::Closed => Err(Error::OutcomeUnknown),
        }
    }
}
