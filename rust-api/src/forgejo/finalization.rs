//! Terminal workflow projection without inventing a worker session. The caller
//! must persist its intent and serialize delivery before a remote mutation.
use super::{
    client::{Client, number, object},
    publisher::Error,
    workflow::Status,
};
use crate::json::{self, Object, Value};

#[derive(Debug, PartialEq, Eq)]
pub struct Finalization {
    task: String,
    status: Status,
}
impl Finalization {
    /// Empty task is valid when the workflow fails before stage admission.
    pub fn new(task: &str, status: Status) -> Result<Self, Error> {
        if task.len() > 2048 || task.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            task: task.into(),
            status,
        })
    }
    fn fields(&self) -> Object {
        Object::from([
            ("external_task_id".into(), Value::String(self.task.clone())),
            (
                "status".into(),
                Value::String(
                    match self.status {
                        Status::Completed => "completed",
                        Status::Failed => "failed",
                        Status::Cancelled => "cancelled",
                    }
                    .into(),
                ),
            ),
        ])
    }
    fn matches(&self, row: &Object) -> bool {
        self.fields()
            .iter()
            .all(|(key, value)| row.get(key) == Some(value))
    }
}
impl Client {
    /// Observe the exact terminal status/task pair. A false result does not
    /// authorize retrying a previously uncertain write.
    pub fn observe_finalization(
        &self,
        intent: &Finalization,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        authorize()?;
        let response = self.http.get_json(path).map_err(|_| Error::Unavailable)?;
        if response.status != 200 {
            return Err(Error::Unavailable);
        }
        let row = object(response).map_err(|_| Error::Unavailable)?;
        if row.get("id").and_then(number) != Some(self.task) {
            return Err(Error::Unavailable);
        }
        Ok(intent.matches(&row))
    }
    /// Single PATCH attempt with exact receipt validation. Only lifecycle and
    /// active-task fields are sent, preserving session and result data.
    pub fn finalize_workflow(
        &self,
        intent: &Finalization,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        let body = json::encode(&Value::Object(intent.fields()));
        authorize()?;
        let response = self
            .http
            .patch_json(path, body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        if response.status != 200 {
            return Err(Error::OutcomeUnknown);
        }
        let row = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if row.get("id").and_then(number) != Some(self.task) || !intent.matches(&row) {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}
