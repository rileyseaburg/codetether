//! Issue closure transport. Callers must persist and authorize a closure intent
//! and its explanation before writing. An ambiguous PATCH is never retried here.
use super::{
    client::{Client, number, object},
    publisher::Error,
};
use crate::json::{Object, Value};

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Missing,
    Open,
    Closed,
}

fn state(row: &Object, issue: u64) -> Result<State, Error> {
    if row.get("number").and_then(number) != Some(issue) {
        return Err(Error::Unavailable);
    }
    match row.get("state") {
        Some(Value::String(s)) if s == "open" => Ok(State::Open),
        Some(Value::String(s)) if s == "closed" => Ok(State::Closed),
        _ => Err(Error::Unavailable),
    }
}
impl Client {
    fn closure_path(&self, issue: u64) -> Result<String, Error> {
        if issue == 0 || issue > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        let (root, _) = self
            .path
            .rsplit_once("/agent/tasks/")
            .ok_or(Error::Invalid)?;
        Ok(format!("{root}/issues/{issue}"))
    }
    /// Fresh duplicate validation or reconciliation. A 404 is missing, whereas
    /// authorization, provider errors and malformed receipts remain errors.
    pub fn observe_issue(
        &self,
        issue: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<State, Error> {
        let path = self.closure_path(issue)?;
        authorize()?;
        let response = self.http.get_json(&path).map_err(|_| Error::Unavailable)?;
        if response.status == 404 {
            return Ok(State::Missing);
        }
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        state(&object(response).map_err(|_| Error::Unavailable)?, issue)
    }
    /// Single write attempt; only an exact issue-number/closed-state receipt
    /// confirms success. Observation of closed later does not prove who closed it.
    pub fn close_issue(
        &self,
        issue: u64,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let path = self.closure_path(issue)?;
        authorize()?;
        let response = self
            .http
            .patch_json(&path, br#"{"state":"closed"}"#)
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 201 && response.status != 200 {
            return Err(Error::OutcomeUnknown);
        }
        let row = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if state(&row, issue).map_err(|_| Error::OutcomeUnknown)? != State::Closed {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}
