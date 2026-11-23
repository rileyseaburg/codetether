//! Read the native writer request between matching, same-repository PR snapshots.
//! This is observed binding evidence, not acquisition of native execution ownership.
use super::{
    client::{Client, number, object},
    publisher::Error,
    pull_request::PullRequest,
    recovery_plan,
    review_handoff::Draft,
};
use crate::json::{Object, Value};

pub struct ObservedWriter {
    pr: PullRequest,
    request: Object,
    repository: String,
    issue: u64,
}
impl ObservedWriter {
    pub fn native_task(&self) -> u64 {
        self.request
            .get("id")
            .and_then(number)
            .expect("validated native task")
    }
    pub fn repository(&self) -> &str {
        &self.repository
    }
    pub fn pull_request(&self) -> &PullRequest {
        &self.pr
    }
    pub fn issue(&self) -> u64 {
        self.issue
    }
    pub fn prepare(
        &self,
        owner: &Object,
        source: &Object,
        history: &recovery_plan::History,
        blocked_evidence: bool,
    ) -> Result<Draft, recovery_plan::Error> {
        recovery_plan::prepare(
            owner,
            &self.pr,
            recovery_plan::Writer {
                source,
                native_request: &self.request,
                head_repository: &self.repository,
            },
            history,
            blocked_evidence,
        )
    }
}
fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str, Error> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(Error::Unavailable),
    }
}
impl Client {
    /// Observe the bound native request even after the PR head advances.
    /// Cancellation is returned as evidence so callers can stop local work.
    /// This does not establish current PR ownership or authorize a new write.
    pub fn read_recovery_request(
        &self,
        issue: u64,
        branch: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Object, Error> {
        if issue == 0 || issue > i64::MAX as u64 || branch.is_empty() {
            return Err(Error::Invalid);
        }
        let path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        authorize()?;
        let request = object(self.http.get_json(path).map_err(|_| Error::Unavailable)?)
            .map_err(|_| Error::Unavailable)?;
        if request.get("id").and_then(number) != Some(self.task)
            || request.get("issue_index").and_then(number) != Some(issue)
            || text(&request, "operation")? != "fix"
            || text(&request, "branch")? != branch
            || !matches!(
                text(&request, "status")?,
                "pending" | "accepted" | "running" | "completed" | "failed" | "cancelled"
            )
        {
            return Err(Error::Unavailable);
        }
        Ok(request)
    }

    /// Uses this client's configured native task ID and destination only.
    /// Caller rechecks tenant, workspace, both PR/issue pause controls, and source
    /// ownership before every request and again before admitting a coding task.
    pub fn observe_recovery_writer(
        &self,
        pr_number: u64,
        head: &str,
        issue: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<ObservedWriter, Error> {
        if issue == 0 || issue > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        let snapshot = |row: Object| -> Result<(PullRequest, String), Error> {
            let Some(Value::Object(h)) = row.get("head") else {
                return Err(Error::Unavailable);
            };
            let Some(Value::Object(repo)) = h.get("repo") else {
                return Err(Error::Unavailable);
            };
            if text(repo, "full_name")? != self.repository() {
                return Err(Error::Unavailable);
            }
            super::review_capture::bound(row, pr_number, head)
        };
        let (before, base) = snapshot(self.pull_request_record(pr_number, &mut authorize)?)?;
        let request = self.read_recovery_request(issue, &before.branch, &mut authorize)?;
        if text(&request, "status")? == "cancelled" {
            return Err(Error::Unavailable);
        }
        let (after, latest_base) = snapshot(self.pull_request_record(pr_number, &mut authorize)?)?;
        if after.branch != before.branch || after.head_sha != before.head_sha || latest_base != base
        {
            return Err(Error::Unavailable);
        }
        Ok(ObservedWriter {
            pr: after,
            request,
            repository: self.repository().into(),
            issue,
        })
    }
}
