//! Session linkage is independent of workflow-owned lifecycle state.
use super::{
    client::{Client, number, object},
    publisher::Error,
};
use crate::json::{self, Object, Value};

#[derive(Clone, Copy)]
pub enum State {
    Pending,
    Accepted,
    Running,
    Completed,
    Failed,
    Cancelled,
}
impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}
impl Client {
    /// Stage/progress publication must not change workflow-owned status.
    pub fn link_session(&mut self, task: &str, session: &str) -> Result<(), Error> {
        self.update(task, session, None, None, None)
    }
    /// Only the trusted workflow owner should invoke this lifecycle operation.
    /// An absent result/error preserves the remote field rather than clearing it.
    pub fn set_workflow_state(
        &mut self,
        task: &str,
        session: &str,
        state: State,
        result: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), Error> {
        self.update(task, session, Some(state), result, error)
    }
    fn update(
        &mut self,
        task: &str,
        session: &str,
        state: Option<State>,
        result: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), Error> {
        if [task, session]
            .iter()
            .any(|s| s.is_empty() || s.len() > 2048 || s.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
        if [result, error]
            .into_iter()
            .flatten()
            .any(|s| s.len() > 256 * 1024)
        {
            return Err(Error::Invalid);
        }
        let mut payload = Object::from([
            ("external_task_id".into(), Value::String(task.into())),
            ("external_session_id".into(), Value::String(session.into())),
        ]);
        if let Some(state) = state {
            payload.insert("status".into(), Value::String(state.as_str().into()));
        }
        if let Some(result) = result {
            payload.insert("result".into(), Value::String(result.into()));
        }
        if let Some(error) = error {
            payload.insert("error".into(), Value::String(error.into()));
        }
        let body = json::encode(&Value::Object(payload));
        if body.len() > 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        let response = self
            .http
            .patch_json(path, body.as_bytes())
            .map_err(|_| Error::OutcomeUnknown)?;
        let receipt = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if receipt.get("id").and_then(number) != Some(self.task)
            || receipt.get("external_task_id") != Some(&Value::String(task.into()))
            || receipt.get("external_session_id") != Some(&Value::String(session.into()))
            || state.is_some_and(|state| {
                receipt.get("status") != Some(&Value::String(state.as_str().into()))
            })
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}

impl Client {
    /// Idempotent task handoff; no session is invented before the worker starts.
    pub fn handoff_task(
        &self,
        task: &str,
        head: &str,
        branch: &str,
        state: State,
    ) -> Result<(), Error> {
        if task.is_empty()
            || task.len() > 1024
            || task.chars().any(char::is_control)
            || !matches!(head.len(), 40 | 64)
            || !head.bytes().all(|b| b.is_ascii_hexdigit())
            || branch.is_empty()
            || branch.len() > 1024
            || branch.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let fields = Object::from([
            ("external_task_id".into(), Value::String(task.into())),
            ("head_sha".into(), Value::String(head.into())),
            ("branch".into(), Value::String(branch.into())),
            ("status".into(), Value::String(state.as_str().into())),
        ]);
        let path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        let response = self
            .http
            .patch_json(
                path,
                json::encode(&Value::Object(fields.clone())).as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        let receipt = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if receipt.get("id").and_then(number) != Some(self.task)
            || fields.iter().any(|(k, v)| receipt.get(k) != Some(v))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}

impl Client {
    /// A trusted standalone workflow owner can report a failure before any
    /// worker session exists. Omit the session field so existing links survive.
    pub fn fail_without_session(
        &self,
        task: &str,
        error: &str,
        mut authorize: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if task.is_empty()
            || task.len() > 2048
            || task.chars().any(char::is_control)
            || error.is_empty()
            || error.len() > 256 * 1024
        {
            return Err(Error::Invalid);
        }
        let fields = Object::from([
            ("external_task_id".into(), Value::String(task.into())),
            ("status".into(), Value::String("failed".into())),
            ("error".into(), Value::String(error.into())),
        ]);
        let path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        authorize()?;
        let response = self
            .http
            .patch_json(
                path,
                json::encode(&Value::Object(fields.clone())).as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        authorize().map_err(|_| Error::OutcomeUnknown)?;
        let receipt = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if receipt.get("id").and_then(number) != Some(self.task)
            || fields.iter().any(|(k, v)| receipt.get(k) != Some(v))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}

impl Client {
    /// Link a prepared execution without inventing a commit, branch, or session.
    pub fn handoff_execution(&self, task: &str, state: State) -> Result<(), Error> {
        if task.is_empty() || task.len() > 1024 || task.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let fields = Object::from([
            ("external_task_id".into(), Value::String(task.into())),
            ("status".into(), Value::String(state.as_str().into())),
        ]);
        let path = self.path.strip_suffix("/events").ok_or(Error::Invalid)?;
        let response = self
            .http
            .patch_json(
                path,
                json::encode(&Value::Object(fields.clone())).as_bytes(),
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        let receipt = object(response).map_err(|_| Error::OutcomeUnknown)?;
        if receipt.get("id").and_then(number) != Some(self.task)
            || fields.iter().any(|(k, v)| receipt.get(k) != Some(v))
        {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}
