//! Commit status transport for the existing Harvester review check.
use super::{
    client::{Client, number, object},
    publisher::Error,
};
use crate::json::{self, Object, Value};

pub const CONTEXT: &str = "CodeTether / Harvester Review";
pub struct CommitStatus {
    state: String,
    description: String,
    target_url: String,
}
impl CommitStatus {
    pub fn new(state: &str, description: &str, target_url: &str) -> Result<Self, Error> {
        if !matches!(state, "pending" | "success" | "failure" | "error")
            || description.chars().count() > 140
            || description.chars().any(char::is_control)
            || target_url.len() > 8192
            || target_url.chars().any(char::is_control)
            || !(target_url.starts_with("https://") || target_url.starts_with("http://"))
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            state: state.into(),
            description: description.into(),
            target_url: target_url.into(),
        })
    }
    fn matches(&self, row: &Object) -> bool {
        [
            ("context", CONTEXT),
            ("status", self.state.as_str()),
            ("description", self.description.as_str()),
            ("target_url", self.target_url.as_str()),
        ]
        .iter()
        .all(|(key, value)| row.get(*key) == Some(&Value::String((*value).into())))
    }
}
impl Client {
    /// Only the current status for this context is a receipt; superseded status
    /// history must not turn a later pending/failure check into a success.
    pub fn find_commit_status(
        &self,
        head: &str,
        status: &CommitStatus,
        authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<u64>, Error> {
        let checks = self.commit_checks(head, authorize)?;
        for row in checks {
            if row.get("context") == Some(&Value::String(CONTEXT.into())) {
                return if status.matches(&row) {
                    row.get("id")
                        .and_then(number)
                        .filter(|id| *id > 0)
                        .map(Some)
                        .ok_or(Error::Unavailable)
                } else {
                    Ok(None)
                };
            }
        }
        Ok(None)
    }
    /// One attempt only. Callers persist intent before invoking and reconcile
    /// uncertain responses through find_commit_status.
    pub fn create_commit_status(
        &self,
        head: &str,
        status: &CommitStatus,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<u64, Error> {
        if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid);
        }
        let (repo, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        let payload = json::encode(&Value::Object(Object::from([
            ("state".into(), Value::String(status.state.clone())),
            ("context".into(), Value::String(CONTEXT.into())),
            (
                "description".into(),
                Value::String(status.description.clone()),
            ),
            (
                "target_url".into(),
                Value::String(status.target_url.clone()),
            ),
        ])));
        authorize()?;
        let response = self
            .http
            .post_json(&format!("{repo}/statuses/{head}"), payload.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 201 {
            return Err(Error::OutcomeUnknown);
        }
        let row = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if !status.matches(&row) {
            return Err(Error::OutcomeUnknown);
        }
        row.get("id")
            .and_then(number)
            .filter(|id| *id > 0 && *id <= i64::MAX as u64)
            .ok_or(Error::OutcomeUnknown)
    }
}
