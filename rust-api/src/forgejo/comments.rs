//! Terminal-comment transport. A caller must serialize delivery and persist an
//! intent before POST: a missing read after an uncertain write is not retry proof.
use super::{
    client::{Client, number, object},
    publisher::Error,
};
use crate::json::{self, Object, Value};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

pub struct TerminalComment {
    marker: String,
    body: String,
}
/// Explanation attached to an immutable triage decision. The constructor does
/// not authorize closure or establish that a duplicate is still open.
pub struct TriageComment(TerminalComment);
impl TriageComment {
    pub fn new(task: &str, issue: u64, decision: &super::triage::Decision) -> Result<Self, Error> {
        if issue == 0 || issue > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        let message = match decision {
            super::triage::Decision::Proceed => return Err(Error::Invalid),
            super::triage::Decision::Duplicate { number } => {
                if *number == 0 || *number > i64::MAX as u64 || *number == issue {
                    return Err(Error::Invalid);
                }
                format!(
                    "## CodeTether triage\n\nClosing as a duplicate of #{number}, which already covers this defect. No code was changed."
                )
            }
            super::triage::Decision::NotNeeded { reason } => {
                if reason.chars().count() > 300 || reason.chars().any(char::is_control) {
                    return Err(Error::Invalid);
                }
                let reason = if reason.is_empty() {
                    "The evidence describes expected behaviour."
                } else {
                    reason
                };
                format!(
                    "## CodeTether triage\n\nClosing: no change is needed. {reason} No code was changed. Reopen if this is a real defect."
                )
            }
        };
        Self::from_message(task, &message)
    }
    fn from_message(task: &str, message: &str) -> Result<Self, Error> {
        // Reuse the established task-ID and message bounds, with a distinct
        // legacy triage marker so terminal and triage receipts cannot alias.
        TerminalComment::new(task, message)?;
        if message.contains("<!-- codetether-triage:") {
            return Err(Error::Invalid);
        }
        let marker = format!("<!-- codetether-triage:{task} -->");
        Ok(Self(TerminalComment {
            body: format!("{message}\n\n{marker}"),
            marker,
        }))
    }
    /// Recorded text survives later prompt/template changes without rendering
    /// a different explanation for an already-started remote write.
    pub fn from_recorded(task: &str, body: &str) -> Result<Self, Error> {
        let suffix = format!("\n\n<!-- codetether-triage:{task} -->");
        Self::from_message(task, body.strip_suffix(&suffix).ok_or(Error::Invalid)?)
    }
    pub fn body(&self) -> &str {
        &self.0.body
    }
}
impl TerminalComment {
    /// Preserve the Python terminal marker for reconciliation during migration.
    /// The message is rendered by the trusted workflow, not a raw model response.
    pub fn new(task: &str, message: &str) -> Result<Self, Error> {
        if task.is_empty()
            || task.len() > 256
            || !task
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            || message.is_empty()
            || message.len() > 60_000
            || message.contains("<!-- codetether-forgejo-terminal:")
        {
            return Err(Error::Invalid);
        }
        let marker = format!("<!-- codetether-forgejo-terminal:{task} -->");
        let body = format!("{message}\n\n{marker}");
        Ok(Self { marker, body })
    }
    /// Reuse an immutable delivery intent across configuration/key rotation.
    pub fn from_recorded(task: &str, body: &str) -> Result<Self, Error> {
        let suffix = format!("\n\n<!-- codetether-forgejo-terminal:{task} -->");
        let message = body.strip_suffix(&suffix).ok_or(Error::Invalid)?;
        Self::new(task, message)
    }
    pub(crate) fn is_for_task(&self, task: &str) -> bool {
        self.marker == format!("<!-- codetether-forgejo-terminal:{task} -->")
    }
    pub fn body(&self) -> &str {
        &self.body
    }
}
impl Client {
    fn comment_path(&self, issue: u64) -> Result<String, Error> {
        if issue == 0 {
            return Err(Error::Invalid);
        }
        let (repo, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        Ok(format!("{repo}/issues/{issue}/comments"))
    }
    /// Scan every page, including a terminating empty page. Never infer the
    /// server's page-size cap from the requested limit or follow remote URLs.
    /// Authorization is refreshed before every request. This is read-only.
    pub fn find_terminal_comment(
        &self,
        issue: u64,
        comment: &TerminalComment,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<u64>, Error> {
        self.find_comment(issue, comment, false, authorize)
    }
    pub fn find_triage_comment(
        &self,
        issue: u64,
        comment: &TriageComment,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<u64>, Error> {
        self.find_comment(issue, &comment.0, true, authorize)
    }
    pub fn create_triage_comment(
        &self,
        issue: u64,
        comment: &TriageComment,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<u64, Error> {
        self.create_terminal_comment(issue, &comment.0, authorize)
    }
    fn find_comment(
        &self,
        issue: u64,
        comment: &TerminalComment,
        exact: bool,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<u64>, Error> {
        let path = self.comment_path(issue)?;
        let started = Instant::now();
        let mut seen = BTreeSet::new();
        let mut found = None;
        for page in 1..=100 {
            if started.elapsed() >= Duration::from_secs(30) {
                return Err(Error::Unavailable);
            }
            authorize()?;
            let response = self
                .http
                .get_json(&format!("{path}?page={page}&limit=50"))
                .map_err(|_| Error::Unavailable)?;
            if response.status != 200 {
                return Err(Error::Unavailable);
            }
            let Value::Array(rows) =
                json::parse(std::str::from_utf8(&response.body).map_err(|_| Error::Unavailable)?)
                    .map_err(|_| Error::Unavailable)?
            else {
                return Err(Error::Unavailable);
            };
            if rows.is_empty() {
                return Ok(found);
            }
            if rows.len() > 50 {
                return Err(Error::Unavailable);
            }
            for row in rows {
                let Value::Object(row) = row else {
                    return Err(Error::Unavailable);
                };
                let id = row
                    .get("id")
                    .and_then(number)
                    .filter(|id| *id > 0)
                    .ok_or(Error::Unavailable)?;
                if !seen.insert(id) {
                    return Err(Error::Unavailable);
                }
                let Some(Value::String(body)) = row.get("body") else {
                    return Err(Error::Unavailable);
                };
                if body.lines().any(|line| line == comment.marker) {
                    if exact && body != &comment.body {
                        return Err(Error::Unavailable);
                    }
                    // Multiple matching comments require reconciliation, not another POST.
                    if found.replace(id).is_some() {
                        return Err(Error::Unavailable);
                    }
                }
            }
        }
        Err(Error::Unavailable)
    }
    /// Exactly one POST attempt, with an exact body receipt. Any ambiguous
    /// response is OutcomeUnknown and must be reconciled without blindly retrying.
    pub fn create_terminal_comment(
        &self,
        issue: u64,
        comment: &TerminalComment,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<u64, Error> {
        let path = self.comment_path(issue)?;
        let payload = json::encode(&Value::Object(Object::from([(
            "body".into(),
            Value::String(comment.body.clone()),
        )])));
        authorize()?;
        let response = self
            .http
            .post_json(&path, payload.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 201 {
            return Err(Error::OutcomeUnknown);
        }
        let receipt = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if receipt.get("body") != Some(&Value::String(comment.body.clone())) {
            return Err(Error::OutcomeUnknown);
        }
        receipt
            .get("id")
            .and_then(number)
            .filter(|id| *id > 0)
            .ok_or(Error::OutcomeUnknown)
    }
}

mod workflow;
pub use workflow::WorkflowComment;
